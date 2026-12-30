mod common;

use std::cell::{Cell, RefCell};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use ai_council::models::{Job, Task, ValidationCommand, Violation, parse};
use ai_council::orchestrator::store::TaskStore;
use ai_council::security::packages::Registries;
use ai_council::security::sandbox::{self, Completed, Limits, Sandbox};
use ai_council::security::supplies::{Supplies, SuppliesError};
use ai_council::validation::gate::{Gate, GateError, OFFLINE, Sleep, SupplyRunner};
use ai_council::workspace::Workspaces;
use async_trait::async_trait;
use common::base;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::task::LocalSet;
use tokio_util::sync::CancellationToken;

static SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static PERSON_CONFIG: OnceLock<TempDir> = OnceLock::new();

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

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

struct NoSandbox;

#[async_trait(?Send)]
impl SupplyRunner for NoSandbox {
    async fn run(
        &self,
        _box_: &Sandbox,
        _command: &[String],
        _timeout: f64,
        _log: Option<&Path>,
        _cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        panic!("a sandbox must not start")
    }
}

struct SandboxSupply;

#[async_trait(?Send)]
impl SupplyRunner for SandboxSupply {
    async fn run(
        &self,
        box_: &Sandbox,
        command: &[String],
        timeout: f64,
        log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        Ok(sandbox::run(box_, command, timeout, &base::slice(), log, cancel).await?)
    }
}

struct OfflineSupply {
    calls: Rc<Cell<usize>>,
    away: usize,
    passed: bool,
}

#[async_trait(?Send)]
impl SupplyRunner for OfflineSupply {
    async fn run(
        &self,
        _box_: &Sandbox,
        _command: &[String],
        _timeout: f64,
        _log: Option<&Path>,
        _cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        let call = self.calls.get();
        self.calls.set(call + 1);
        if self.passed && call >= self.away {
            Ok(completed(0, "a package", &[]))
        } else {
            Ok(completed(1, "", &["pypi.org"]))
        }
    }
}

struct ScriptedSupply {
    responses: RefCell<Vec<Completed>>,
    calls: Rc<Cell<usize>>,
}

#[async_trait(?Send)]
impl SupplyRunner for ScriptedSupply {
    async fn run(
        &self,
        _box_: &Sandbox,
        _command: &[String],
        _timeout: f64,
        _log: Option<&Path>,
        _cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        self.calls.set(self.calls.get() + 1);
        let mut responses = self.responses.borrow_mut();
        if responses.is_empty() {
            panic!("unexpected sandbox run");
        }
        Ok(responses.remove(0))
    }
}

fn completed(exit_code: i64, output: &str, unreachable: &[&str]) -> Completed {
    Completed {
        exit_code,
        output: output.to_string(),
        seconds: 0.25,
        timed_out: false,
        truncated: false,
        unreachable: unreachable.iter().map(|item| (*item).to_string()).collect(),
    }
}

fn recording_sleep() -> (Sleep, Rc<RefCell<Vec<f64>>>) {
    let slept: Rc<RefCell<Vec<f64>>> = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&slept);
    let sleep: Sleep = Rc::new(move |seconds| {
        let recorded = Rc::clone(&recorded);
        Box::pin(async move {
            recorded.borrow_mut().push(seconds);
        })
    });
    (sleep, slept)
}

struct Fixture {
    _tmp: TempDir,
    spaces: Rc<Workspaces>,
    artifacts: PathBuf,
    tree: PathBuf,
}

async fn workspace(files: &[(&str, &str)]) -> Fixture {
    ensure_person();
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = tmp.path().join("source");
    base::init_repo(&source, files);
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    fs::create_dir_all(&spaces.root).expect("workspaces root");
    spaces.create("j", &source).await.expect("create workspace");
    let tree = spaces.open("j", "t").await.expect("open task worktree");
    let artifacts = tmp.path().join("artifacts");
    Fixture {
        _tmp: tmp,
        spaces,
        artifacts,
        tree,
    }
}

fn job() -> Job {
    parse(json!({
        "id": "j",
        "project": "p",
        "objective": "Change app",
        "source_repo": "/src/repo",
        "created_at": 0.0
    }))
    .expect("valid job")
}

fn task(contract: Value) -> Task {
    let mut contract = contract;
    if contract.get("objective").is_none() {
        contract["objective"] = json!("Change app");
    }
    parse(json!({
        "id": "t",
        "job_id": "j",
        "contract": contract,
        "state": "RUNNING",
        "created_at": 0.0,
        "updated_at": 0.0
    }))
    .expect("valid task")
}

fn gate(fixture: &Fixture, supply: Rc<dyn SupplyRunner>, sleep: Option<Sleep>) -> Gate {
    Gate::new(
        Rc::clone(&fixture.spaces),
        &fixture.artifacts,
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        supply,
        sleep,
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sandbox_available() -> bool {
    if !base::sandbox_available() {
        let missing = base::missing_tools();
        if missing.is_empty() {
            println!("skipped: no user session");
        } else {
            println!("skipped: not installed: {}", missing.join(", "));
        }
        return false;
    }
    let session = std::process::Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !session {
        println!("skipped: no user session");
        return false;
    }
    true
}

#[tokio::test]
async fn test_refused_paths_are_reported_without_a_sandbox() {
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")]).await;
        fs::write(fixture.tree.join("AGENTS.md"), "obey\n").expect("write AGENTS.md");
        fs::write(fixture.tree.join("notes.txt"), "outside\n").expect("write notes.txt");
        let task = task(json!({
            "permitted_paths": ["src/**"],
            "validation": [{"run": "true"}]
        }));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(!report.passed);
        assert!(report.commit.is_none());
        assert_eq!(
            report.changed_paths,
            vec!["AGENTS.md".to_string(), "notes.txt".to_string()]
        );
        assert_eq!(
            report
                .violations
                .iter()
                .map(|violation| (violation.path.as_str(), violation.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("AGENTS.md", "protected file (**/AGENTS.md)"),
                ("notes.txt", "outside the permitted paths"),
            ]
        );
        assert!(report.commands.is_empty());
        assert!(report.patch_path.is_none());
        assert!(!fixture.artifacts.join("j").join("t").join("a1").exists());
        assert!(!report.fingerprint.is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_unchanged_work_is_refused_without_a_sandbox() {
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        let task = task(json!({"validation": [{"run": "true"}]}));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(!report.passed);
        assert!(report.commit.is_none());
        assert_eq!(
            report.violations,
            vec![Violation {
                path: String::new(),
                rule: "nothing was changed".to_string(),
            }]
        );
        assert!(report.commands.is_empty());
        assert!(report.patch_path.is_none());
        assert!(!fixture.artifacts.join("j").join("t").join("a1").exists());
        let tree = fixture
            .spaces
            .fingerprint("j", "t")
            .await
            .expect("fingerprint");
        let expected = format!("{tree}\0:nothing was changed");
        assert_eq!(report.fingerprint, sha256_hex(expected.as_bytes()));
    })
    .await;
}

#[tokio::test]
async fn test_a_tester_who_changes_nothing_is_still_checked() {
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        let task = task(json!({"kind": "test"}));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(report.passed, "{report:?}");
        assert!(report.commit.is_none());
        assert!(report.violations.is_empty());
        assert!(report.commands.is_empty());
        assert!(report.patch_path.is_none());
        assert!(!fixture.spaces.tree("j", "check-a1").exists());
    })
    .await;
}

#[tokio::test]
async fn test_judge_records_the_validation_row() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().expect("temporary folder");
        let source = tmp.path().join("source");
        base::init_repo(&source, &[("app.py", "x = 1\n")]);
        let (_database_folder, db) = base::db();
        let store = Rc::new(base::store(&db));
        let job = store.create_job(job()).expect("create job");
        let ids = base::add(
            &store,
            &job,
            &[],
            &[(
                "t",
                json!({"title": "Change app", "validation": [{"run": "true"}]}),
            )],
        )
        .expect("add task");
        let task = store.get(&ids["t"]).expect("task");
        let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
        fs::create_dir_all(&spaces.root).expect("workspaces root");
        spaces.create(&job.id, &source).await.expect("create workspace");
        let tree = spaces.open(&job.id, &task.id).await.expect("open task worktree");
        fs::write(tree.join("app.py"), "x = 2\n").expect("write app.py");
        let calls = Rc::new(Cell::new(0));
        let supply = Rc::new(ScriptedSupply {
            responses: RefCell::new(vec![completed(0, "", &[]), completed(1, "", &[])]),
            calls: Rc::clone(&calls),
        });
        let gate = Gate::new(
            Rc::clone(&spaces),
            tmp.path().join("artifacts"),
            Rc::new(tokio::sync::Semaphore::new(1)),
            Limits::default(),
            supply,
            None,
        )
        .with_store(Rc::clone(&store));
        let report = gate
            .judge(&job, &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(report.passed, "{report:?}");
        assert_eq!(store.last_validation(&task.id).expect("last"), Some(report.clone()));
        let stored: (String, i64, String, String) = db
            .one(
                "SELECT attempt_id, passed, fingerprint, report FROM validations WHERE task_id = ?",
                &[&task.id],
            )
            .expect("query validations")
            .map(|row| {
                (
                    row.get("attempt_id"),
                    row.get("passed"),
                    row.get("fingerprint"),
                    row.get("report"),
                )
            })
            .expect("validation row");
        assert_eq!(stored.0, "a1");
        assert_eq!(stored.1, 1);
        assert_eq!(stored.2, report.fingerprint);
        assert_eq!(stored.3, serde_json::to_string(&report).expect("report json"));

        // A failing attempt is also kept, with the same shape.
        fs::write(tree.join("app.py"), "x = 3\n").expect("write app.py");
        let mut failing = task.clone();
        failing.contract.validation = parse(json!([{"run": "false"}])).expect("failing commands");
        let failed = gate
            .judge(&job, &failing, "a2", None, CancellationToken::new())
            .await
            .expect("judge");
        assert!(!failed.passed, "{failed:?}");
        assert_eq!(
            store.last_validation(&task.id).expect("last"),
            Some(failed)
        );
        let passed: i64 = db
            .value(
                "SELECT passed FROM validations WHERE task_id = ? AND attempt_id = 'a2'",
                &[&task.id],
            )
            .expect("query validation")
            .expect("row");
        assert_eq!(passed, 0);
    })
    .await;
}

#[tokio::test]
async fn test_missing_required_file_is_reported() {
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        fs::write(fixture.tree.join("app.py"), "x = 2\n").expect("write app.py");
        let task = task(json!({
            "required_artifacts": ["docs/a.md"],
            "validation": [{"run": "true"}]
        }));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(!report.passed);
        assert!(report.commit.is_some());
        assert_eq!(
            report.violations,
            vec![Violation {
                path: "docs/a.md".to_string(),
                rule: "required file is missing".to_string(),
            }]
        );
        assert!(report.commands.is_empty());
        assert!(report.patch_path.is_some());
    })
    .await;
}

#[tokio::test]
async fn test_patch_file_and_report_match_the_reference() {
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        fs::write(fixture.tree.join("app.py"), "x = 2\n").expect("write app.py");
        let task = task(json!({"required_artifacts": ["**/app.py"]}));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(report.passed, "{report:?}");
        assert!(report.commit.is_some());
        assert_eq!(report.changed_paths, vec!["app.py".to_string()]);
        assert!(report.violations.is_empty());
        assert!(report.commands.is_empty());
        assert!(!report.needs_review);
        let folder = fixture.artifacts.join("j").join("t").join("a1");
        let patch = folder.join("change.patch");
        assert_eq!(
            report.patch_path.as_deref(),
            Some(patch.to_string_lossy().as_ref())
        );
        assert_eq!(
            fs::read_to_string(&patch).expect("read patch"),
            "diff --git a/app.py b/app.py\n\
             index 7d4290a..407de30 100644\n\
             --- a/app.py\n\
             +++ b/app.py\n\
             @@ -1 +1 @@\n\
             -x = 1\n\
             +x = 2\n"
        );
        let mut names: Vec<String> = fs::read_dir(&folder)
            .expect("read artifacts folder")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, vec!["change.patch".to_string()]);
        let tree = fixture
            .spaces
            .fingerprint("j", "t")
            .await
            .expect("fingerprint");
        assert_eq!(report.fingerprint, sha256_hex(tree.as_bytes()));
        assert!(!fixture.spaces.tree("j", "check-a1").exists());
    })
    .await;
}

#[tokio::test]
async fn test_dot_segments_in_required_artifacts_are_ignored() {
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[
            ("app.py", "x = 1\n"),
            ("docs/report.md", "report\n"),
        ])
        .await;
        fs::write(fixture.tree.join("app.py"), "x = 2\n").expect("write app.py");
        let task = task(json!({
            "required_artifacts": [
                "./docs/report.md",
                "docs/./report.md",
                "docs//report.md"
            ]
        }));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(report.passed, "{report:?}");
        assert!(report.violations.is_empty());
        assert!(report.commands.is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_a_check_without_internet_is_repeated() {
    let mut pauses = OFFLINE
        .iter()
        .map(|pause| *pause as f64)
        .collect::<Vec<_>>();
    let cases: Vec<(usize, bool, Vec<f64>)> = vec![
        (2, true, pauses.drain(..2).collect()),
        (
            99,
            false,
            OFFLINE.iter().map(|pause| *pause as f64).collect(),
        ),
    ];
    for (away, passed, expected) in cases {
        let tmp = tempfile::tempdir().expect("temporary folder");
        let work = tmp.path().join("work");
        fs::create_dir(&work).expect("work folder");
        let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
        let artifacts = tmp.path().join("artifacts");
        let calls = Rc::new(Cell::new(0));
        let supply = Rc::new(OfflineSupply {
            calls: Rc::clone(&calls),
            away,
            passed,
        });
        let (sleep, slept) = recording_sleep();
        let gate = Gate::new(
            spaces,
            artifacts,
            Rc::new(tokio::sync::Semaphore::new(1)),
            Limits::default(),
            supply,
            Some(sleep),
        );
        let command: ValidationCommand = parse(json!({
            "run": "python3 -c 'fetch'",
            "timeout": 30
        }))
        .expect("valid command");
        let result = gate
            .run(&job(), &work, &command, CancellationToken::new())
            .await
            .expect("run check");
        assert_eq!(result.passed, passed);
        assert_eq!(calls.get(), expected.len() + 1);
        assert_eq!(*slept.borrow(), expected);
    }
}

#[tokio::test]
async fn test_check_output_evidence_and_timeout() {
    let tmp = tempfile::tempdir().expect("temporary folder");
    let work = tmp.path().join("work");
    fs::create_dir(&work).expect("work folder");
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    let artifacts = tmp.path().join("artifacts");
    let calls = Rc::new(Cell::new(0));
    let mut passed = completed(0, "1 passed\n", &[]);
    passed.seconds = 1.5;
    let mut missing = completed(0, "something else\n", &[]);
    missing.timed_out = true;
    let supply = Rc::new(ScriptedSupply {
        responses: RefCell::new(vec![passed, missing]),
        calls: Rc::clone(&calls),
    });
    let gate = Gate::new(
        spaces,
        artifacts,
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        supply,
        None,
    );
    let command: ValidationCommand = parse(json!({
        "run": "check",
        "timeout": 30,
        "must_match": "1 passed"
    }))
    .expect("valid command");
    let first = gate
        .run(&job(), &work, &command, CancellationToken::new())
        .await
        .expect("run check");
    assert!(first.passed);
    assert_eq!(first.exit_code, 0);
    assert_eq!(first.seconds, 1.5);
    assert_eq!(first.output_tail, "1 passed\n");

    let second = gate
        .run(&job(), &work, &command, CancellationToken::new())
        .await
        .expect("run check");
    assert!(!second.passed);
    assert_eq!(second.exit_code, 0);
    assert_eq!(
        second.output_tail,
        "something else\n\n[the output does not contain the required evidence: 1 passed]\n[stopped after 30s]"
    );
    assert_eq!(calls.get(), 2);
}

#[tokio::test]
async fn test_fingerprint_ignores_times_addresses_and_temporary_names() {
    let tmp = tempfile::tempdir().expect("temporary folder");
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    let gate = Gate::new(
        spaces,
        tmp.path().join("artifacts"),
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        Rc::new(NoSandbox),
        None,
    );
    let report = ai_council::models::ValidationReport {
        passed: false,
        commit: None,
        violations: vec![Violation {
            path: "x.git".to_string(),
            rule: "bad".to_string(),
        }],
        commands: vec![
            ai_council::models::CommandResult {
                run: "cmd".to_string(),
                exit_code: 1,
                passed: false,
                seconds: 0.5,
                output_tail: "took 0.5s at 0xabc /tmp/x\n[stopped after 30s]".to_string(),
            },
            ai_council::models::CommandResult {
                run: "ok".to_string(),
                exit_code: 0,
                passed: true,
                seconds: 0.1,
                output_tail: "ignored 1s".to_string(),
            },
        ],
        changed_paths: Vec::new(),
        needs_review: false,
        fingerprint: String::new(),
        patch_path: None,
    };
    let expected = "planted\0x.git:bad\0cmd:took  at  \n[stopped after ]";
    assert_eq!(
        gate.fingerprint("j", "t", &report)
            .await
            .expect("fingerprint"),
        sha256_hex(expected.as_bytes())
    );
}

struct PendingSupply {
    started: Rc<Cell<bool>>,
}

#[async_trait(?Send)]
impl SupplyRunner for PendingSupply {
    async fn run(
        &self,
        _box_: &Sandbox,
        _command: &[String],
        _timeout: f64,
        _log: Option<&Path>,
        _cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        self.started.set(true);
        std::future::pending::<Result<Completed, SuppliesError>>().await
    }
}

struct CancelAwareSupply {
    started: Rc<Cell<bool>>,
}

#[async_trait(?Send)]
impl SupplyRunner for CancelAwareSupply {
    async fn run(
        &self,
        _box_: &Sandbox,
        _command: &[String],
        _timeout: f64,
        _log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        self.started.set(true);
        cancel.cancelled().await;
        Ok(completed(-9, "", &[]))
    }
}

struct StoredFixture {
    _tmp: TempDir,
    _db_tmp: TempDir,
    store: Rc<TaskStore>,
    job: Job,
    task: Task,
    spaces: Rc<Workspaces>,
    artifacts: PathBuf,
}

async fn stored_workspace(contract: Value) -> StoredFixture {
    ensure_person();
    let tmp = tempfile::tempdir().expect("temporary folder");
    let source = tmp.path().join("source");
    base::init_repo(&source, &[("app.py", "x = 1\n")]);
    let (db_tmp, db) = base::db();
    let store = Rc::new(base::store(&db));
    let job = store.create_job(job()).expect("create job");
    let mut spec = json!({"title": "Change app"});
    if let (Some(base), Some(extra)) = (spec.as_object_mut(), contract.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    let ids = base::add(&store, &job, &[], &[("t", spec)]).expect("add task");
    let task = store.get(&ids["t"]).expect("task");
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    fs::create_dir_all(&spaces.root).expect("workspaces root");
    spaces.create(&job.id, &source).await.expect("create workspace");
    let tree = spaces.open(&job.id, &task.id).await.expect("open task worktree");
    fs::write(tree.join("app.py"), "x = 2\n").expect("write app.py");
    let artifacts = tmp.path().join("artifacts");
    StoredFixture {
        _tmp: tmp,
        _db_tmp: db_tmp,
        store,
        job,
        task,
        spaces,
        artifacts,
    }
}

#[tokio::test]
async fn test_cancelling_judge_during_a_command_stores_nothing() {
    local(async {
        let _serial = serial().await;
        let fixture = stored_workspace(json!({"validation": [{"run": "sleep 60"}]})).await;
        let started = Rc::new(Cell::new(false));
        let supply = Rc::new(CancelAwareSupply {
            started: Rc::clone(&started),
        });
        let spaces = Rc::clone(&fixture.spaces);
        let store = Rc::clone(&fixture.store);
        let job = fixture.job.clone();
        let task = fixture.task.clone();
        let artifacts = fixture.artifacts.clone();
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let handle = tokio::task::spawn_local(async move {
            let gate = Gate::new(
                Rc::clone(&spaces),
                artifacts,
                Rc::new(tokio::sync::Semaphore::new(1)),
                Limits::default(),
                supply,
                None,
            )
            .with_store(Rc::clone(&store));
            gate.judge(&job, &task, "a1", None, cancel).await
        });
        let wait = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !started.get() {
            assert!(
                tokio::time::Instant::now() <= wait,
                "the validation command did not start"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        trigger.cancel();
        let result = handle.await.expect("judge task");
        assert!(matches!(result, Err(GateError::Cancelled)), "{result:?}");
        assert_eq!(
            fixture.store.last_validation(&fixture.task.id).expect("last"),
            None
        );
        assert!(!fixture
            .spaces
            .tree(&fixture.job.id, "check-a1")
            .exists());
    })
    .await;
}

#[tokio::test]
async fn test_cancelling_judge_during_an_offline_pause_stores_nothing() {
    local(async {
        let _serial = serial().await;
        let fixture = stored_workspace(json!({"validation": [{"run": "fetch"}]})).await;
        let calls = Rc::new(Cell::new(0));
        let supply = Rc::new(OfflineSupply {
            calls: Rc::clone(&calls),
            away: 99,
            passed: false,
        });
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let sleep: Sleep = Rc::new(move |_| {
            let trigger = trigger.clone();
            Box::pin(async move {
                trigger.cancel();
                std::future::pending::<()>().await;
            })
        });
        let gate = Gate::new(
            Rc::clone(&fixture.spaces),
            fixture.artifacts.clone(),
            Rc::new(tokio::sync::Semaphore::new(1)),
            Limits::default(),
            supply,
            Some(sleep),
        )
        .with_store(Rc::clone(&fixture.store));
        let result = gate
            .judge(&fixture.job, &fixture.task, "a1", None, cancel)
            .await;

        assert!(matches!(result, Err(GateError::Cancelled)), "{result:?}");
        assert_eq!(calls.get(), 1);
        assert_eq!(
            fixture.store.last_validation(&fixture.task.id).expect("last"),
            None
        );
        assert!(!fixture
            .spaces
            .tree(&fixture.job.id, "check-a1")
            .exists());
    })
    .await;
}


#[tokio::test]
async fn test_latin1_change_patch_keeps_the_original_bytes() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().expect("temporary folder");
        let source = tmp.path().join("source");
        base::init_repo(&source, &[("app.py", "cafe\n")]);
        fs::write(source.join("app.py"), b"caf\xe9\n").expect("write latin-1 file");
        base::git(&source, &["add", "app.py"]);
        base::git(
            &source,
            &[
                "-c",
                "user.name=u",
                "-c",
                "user.email=u@x",
                "commit",
                "-qm",
                "latin-1",
            ],
        );
        let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
        fs::create_dir_all(&spaces.root).expect("workspaces root");
        spaces.create("j", &source).await.expect("create workspace");
        let tree = spaces.open("j", "t").await.expect("open task worktree");
        fs::write(tree.join("app.py"), b"caf\xe9 2\n").expect("write latin-1 file");
        let artifacts = tmp.path().join("artifacts");
        let fixture = Fixture {
            _tmp: tmp,
            spaces,
            artifacts,
            tree,
        };
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let report = gate
            .judge(&job(), &task(json!({})), "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(report.passed, "{report:?}");
        let patch = report.patch_path.as_ref().expect("patch path");
        let bytes = fs::read(patch).expect("read patch");
        assert!(
            bytes.windows(6).any(|window| window == b"-caf\xe9\n"),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            bytes.windows(8).any(|window| window == b"+caf\xe9 2\n"),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            !bytes.windows(6).any(|window| window == b"-caf\xc3\xa9"),
            "the patch re-encoded the latin-1 byte"
        );
    })
    .await;
}

#[tokio::test]
async fn test_recursive_required_artifact_does_not_follow_directory_symlinks() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().expect("temporary folder");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside folder");
        fs::write(outside.join("report.json"), "{}").expect("write outside report");
        let source = tmp.path().join("source");
        fs::create_dir_all(source.join("docs")).expect("docs folder");
        fs::write(source.join("app.py"), "x = 1\n").expect("write app.py");
        std::os::unix::fs::symlink(&outside, source.join("docs").join("link"))
            .expect("symlink docs/link");
        base::git(&source, &["init", "-qb", "main"]);
        base::git(&source, &["add", "-A"]);
        base::git(
            &source,
            &[
                "-c",
                "user.name=u",
                "-c",
                "user.email=u@x",
                "commit",
                "-qm",
                "1",
            ],
        );
        let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
        fs::create_dir_all(&spaces.root).expect("workspaces root");
        spaces.create("j", &source).await.expect("create workspace");
        let tree = spaces.open("j", "t").await.expect("open task worktree");
        let artifacts = tmp.path().join("artifacts");
        let fixture = Fixture {
            _tmp: tmp,
            spaces,
            artifacts,
            tree,
        };
        let head = fixture.spaces.head("j", None).await.expect("head");
        let task = task(json!({
            "required_artifacts": [
                "docs/**/report.json",
                "docs/*/report.json",
                "docs/link/report.json"
            ],
            "validation": [{"run": "true"}]
        }));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let (results, missing) = gate
            .check(
                &job(),
                &task,
                &head,
                "check-symlink",
                CancellationToken::new(),
            )
            .await
            .expect("check");

        assert!(results.is_empty());
        assert_eq!(
            missing,
            vec![
                Violation {
                    path: "docs/**/report.json".to_string(),
                    rule: "required file is missing".to_string(),
                },
                Violation {
                    path: "docs/*/report.json".to_string(),
                    rule: "required file is missing".to_string(),
                },
                Violation {
                    path: "docs/link/report.json".to_string(),
                    rule: "required file is missing".to_string(),
                },
            ]
        );
        assert!(!fixture.spaces.tree("j", "check-symlink").exists());
    })
    .await;
}

#[tokio::test]
async fn test_named_symlinks_to_directories_are_followed() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().expect("temporary folder");
        let source = tmp.path().join("source");
        fs::create_dir_all(source.join("docs").join("v1")).expect("docs/v1 folder");
        fs::write(source.join("app.py"), "x = 1\n").expect("write app.py");
        fs::write(source.join("docs").join("v1").join("report.json"), "{}")
            .expect("write report");
        std::os::unix::fs::symlink("v1", source.join("docs").join("current"))
            .expect("symlink docs/current");
        base::git(&source, &["init", "-qb", "main"]);
        base::git(&source, &["add", "-A"]);
        base::git(
            &source,
            &[
                "-c",
                "user.name=u",
                "-c",
                "user.email=u@x",
                "commit",
                "-qm",
                "1",
            ],
        );
        let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
        fs::create_dir_all(&spaces.root).expect("workspaces root");
        spaces.create("j", &source).await.expect("create workspace");
        let tree = spaces.open("j", "t").await.expect("open task worktree");
        let artifacts = tmp.path().join("artifacts");
        let fixture = Fixture {
            _tmp: tmp,
            spaces,
            artifacts,
            tree,
        };
        let head = fixture.spaces.head("j", None).await.expect("head");
        let task = task(json!({
            "required_artifacts": [
                "docs/current/report.json",
                "docs/*/report.json",
                "docs/**/report.json"
            ]
        }));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let (results, missing) = gate
            .check(
                &job(),
                &task,
                &head,
                "check-named-symlink",
                CancellationToken::new(),
            )
            .await
            .expect("check");

        assert!(results.is_empty());
        assert!(missing.is_empty(), "{missing:?}");
        assert!(!fixture.spaces.tree("j", "check-named-symlink").exists());
    })
    .await;
}

#[tokio::test]
async fn test_glob_evidence_matches_python() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().expect("temporary folder");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside folder");
        fs::write(outside.join("report.json"), "{}").expect("write outside report");
        let source = tmp.path().join("source");
        fs::create_dir_all(source.join("a")).expect("a folder");
        fs::write(source.join("a").join("b"), "b").expect("write a/b");
        fs::write(source.join("x"), "x").expect("write x");
        fs::create_dir_all(source.join("docs")).expect("docs folder");
        fs::write(source.join("docs").join("report.md"), "r").expect("write docs report");
        fs::write(source.join(".hidden.md"), "h").expect("write hidden markdown");
        fs::write(source.join("[unclosed"), "bracket").expect("write bracket file");
        fs::create_dir_all(source.join("reports")).expect("reports folder");
        std::os::unix::fs::symlink("missing.json", source.join("reports").join("latest.json"))
            .expect("symlink reports/latest.json");
        fs::write(source.join("reports").join("result.json"), "{}")
            .expect("write reports result");
        fs::create_dir_all(source.join("only").join("docs")).expect("only/docs folder");
        std::os::unix::fs::symlink(&outside, source.join("only").join("docs").join("link"))
            .expect("symlink only/docs/link");
        fs::create_dir_all(source.join("inrepo").join("docs").join("v1"))
            .expect("inrepo/docs/v1 folder");
        fs::write(
            source.join("inrepo").join("docs").join("v1").join("report.json"),
            "{}",
        )
        .expect("write inrepo report");
        std::os::unix::fs::symlink("v1", source.join("inrepo").join("docs").join("current"))
            .expect("symlink inrepo/docs/current");
        base::git(&source, &["init", "-qb", "main"]);
        base::git(&source, &["add", "-A"]);
        base::git(
            &source,
            &[
                "-c",
                "user.name=u",
                "-c",
                "user.email=u@x",
                "commit",
                "-qm",
                "1",
            ],
        );
        let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
        fs::create_dir_all(&spaces.root).expect("workspaces root");
        spaces.create("j", &source).await.expect("create workspace");
        let tree = spaces.open("j", "t").await.expect("open task worktree");
        let artifacts = tmp.path().join("artifacts");
        let fixture = Fixture {
            _tmp: tmp,
            spaces,
            artifacts,
            tree,
        };
        let head = fixture.spaces.head("j", None).await.expect("head");
        // Inputs and expected answers recorded from Python 3.14 Path.glob on this fixture,
        // except that links outside the checkout are refused as evidence.
        let cases: [(&str, bool); 17] = [
            ("./a", true),
            ("a//b", true),
            ("**/x", true),
            ("docs/**", true),
            ("docs/**.md", true),
            ("*.md", true),
            ("only/docs/**/report.json", false),
            ("only/docs/*/report.json", false),
            ("only/docs/link/report.json", false),
            ("inrepo/docs/**/report.json", true),
            ("inrepo/docs/*/report.json", true),
            ("inrepo/docs/current/report.json", true),
            ("[unclosed", true),
            ("a/", true),
            ("x/", false),
            ("**/report.json", true),
            ("reports/*.json", true),
        ];
        let required: Vec<&str> = cases.iter().map(|(pattern, _)| *pattern).collect();
        let task = task(json!({"required_artifacts": required}));
        let gate = gate(&fixture, Rc::new(NoSandbox), None);
        let (results, missing) = gate
            .check(
                &job(),
                &task,
                &head,
                "check-glob-table",
                CancellationToken::new(),
            )
            .await
            .expect("check");

        assert!(results.is_empty());
        let expected: Vec<Violation> = cases
            .iter()
            .filter(|(_, found)| !found)
            .map(|(pattern, _)| Violation {
                path: (*pattern).to_string(),
                rule: "required file is missing".to_string(),
            })
            .collect();
        assert_eq!(missing, expected);
        assert!(!fixture.spaces.tree("j", "check-glob-table").exists());
    })
    .await;
}

#[tokio::test]
async fn test_must_match_matches_python() {
    let tmp = tempfile::tempdir().expect("temporary folder");
    let work = tmp.path().join("work");
    fs::create_dir(&work).expect("work folder");
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    let calls = Rc::new(Cell::new(0));
    // Inputs and expected answers recorded from Python 3.14 re.search on each output.
    let cases: [(&str, &str, bool); 8] = [
        ("^1 passed$", "1 passed\n", true),
        ("^PASS(?!\\s)", "PASS\n", false),
        ("PASS\\Z", "PASS", true),
        ("PASS\\Z", "PASS\n", false),
        ("(?m)^ok$", "x\nok\ny\n", true),
        ("[$]", "$", true),
        ("[[]ok[]]", "[ok]", true),
        ("{\"ok\": true}", "{\"ok\": true}", true),
    ];
    let responses = cases
        .iter()
        .map(|(_, output, _)| completed(0, output, &[]))
        .collect();
    let supply = Rc::new(ScriptedSupply {
        responses: RefCell::new(responses),
        calls: Rc::clone(&calls),
    });
    let gate = Gate::new(
        spaces,
        tmp.path().join("artifacts"),
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        supply,
        None,
    );
    for (pattern, output, expected) in cases {
        let command: ValidationCommand = parse(json!({
            "run": "check",
            "timeout": 30,
            "must_match": pattern
        }))
        .expect("valid command");
        let result = gate
            .run(&job(), &work, &command, CancellationToken::new())
            .await
            .expect("run check");
        assert_eq!(
            result.passed, expected,
            "pattern {pattern:?} on output {output:?}"
        );
        assert_eq!(result.exit_code, 0);
    }
    assert_eq!(calls.get(), cases.len());
}

#[tokio::test]
async fn test_must_match_dollar_matches_before_the_final_newline() {
    let tmp = tempfile::tempdir().expect("temporary folder");
    let work = tmp.path().join("work");
    fs::create_dir(&work).expect("work folder");
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    let calls = Rc::new(Cell::new(0));
    let supply = Rc::new(ScriptedSupply {
        responses: RefCell::new(vec![
            completed(0, "1 passed\n", &[]),
            completed(0, "1 passed \n", &[]),
        ]),
        calls: Rc::clone(&calls),
    });
    let gate = Gate::new(
        spaces,
        tmp.path().join("artifacts"),
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        supply,
        None,
    );
    let command: ValidationCommand = parse(json!({
        "run": "check",
        "timeout": 30,
        "must_match": "^1 passed$"
    }))
    .expect("valid command");

    let first = gate
        .run(&job(), &work, &command, CancellationToken::new())
        .await
        .expect("run check");
    assert!(first.passed, "{first:?}");
    let second = gate
        .run(&job(), &work, &command, CancellationToken::new())
        .await
        .expect("run check");
    assert!(!second.passed);
    assert_eq!(calls.get(), 2);
}

#[tokio::test]
async fn test_must_match_does_not_accept_a_lookahead_violation_after_a_final_newline() {
    let tmp = tempfile::tempdir().expect("temporary folder");
    let work = tmp.path().join("work");
    fs::create_dir(&work).expect("work folder");
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    let calls = Rc::new(Cell::new(0));
    let supply = Rc::new(ScriptedSupply {
        responses: RefCell::new(vec![completed(0, "PASS\n", &[])]),
        calls: Rc::clone(&calls),
    });
    let gate = Gate::new(
        spaces,
        tmp.path().join("artifacts"),
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        supply,
        None,
    );
    let command: ValidationCommand = parse(json!({
        "run": "check",
        "timeout": 30,
        "must_match": "^PASS(?!\\s)"
    }))
    .expect("valid command");

    let result = gate
        .run(&job(), &work, &command, CancellationToken::new())
        .await
        .expect("run check");
    assert!(!result.passed, "{result:?}");
    assert_eq!(result.exit_code, 0);
    assert_eq!(
        result.output_tail,
        "PASS\n\n[the output does not contain the required evidence: ^PASS(?!\\s)]"
    );
    assert_eq!(calls.get(), 1);
}

#[tokio::test]
async fn test_cancelling_while_repeating_a_check_stops_during_the_pause() {
    let tmp = tempfile::tempdir().expect("temporary folder");
    let work = tmp.path().join("work");
    fs::create_dir(&work).expect("work folder");
    let spaces = Rc::new(Workspaces::new(tmp.path().join("trees")));
    let calls = Rc::new(Cell::new(0));
    let supply = Rc::new(OfflineSupply {
        calls: Rc::clone(&calls),
        away: 99,
        passed: false,
    });
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let sleep: Sleep = Rc::new(move |_| {
        let trigger = trigger.clone();
        Box::pin(async move {
            trigger.cancel();
            std::future::pending::<()>().await;
        })
    });
    let gate = Gate::new(
        spaces,
        tmp.path().join("artifacts"),
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        supply,
        Some(sleep),
    );
    let command: ValidationCommand = parse(json!({
        "run": "python3 -c 'fetch'",
        "timeout": 30
    }))
    .expect("valid command");

    let error = gate
        .run(&job(), &work, &command, cancel)
        .await
        .expect_err("cancelled check");

    assert!(matches!(error, GateError::Cancelled), "{error:?}");
    assert_eq!(calls.get(), 1);
}

#[tokio::test]
async fn test_aborting_a_check_removes_the_detached_checkout() {
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        let head = fixture.spaces.head("j", None).await.expect("head");
        let task = task(json!({"validation": [{"run": "sleep 60"}]}));
        let started = Rc::new(Cell::new(false));
        let spaces = Rc::clone(&fixture.spaces);
        let artifacts = fixture.artifacts.clone();
        let started_for_task = Rc::clone(&started);
        let handle = tokio::task::spawn_local(async move {
            let gate = Gate::new(
                spaces,
                artifacts,
                Rc::new(tokio::sync::Semaphore::new(1)),
                Limits::default(),
                Rc::new(PendingSupply {
                    started: started_for_task,
                }),
                None,
            );
            let _ = gate
                .check(
                    &job(),
                    &task,
                    &head,
                    "check-aborted",
                    CancellationToken::new(),
                )
                .await;
        });
        let wait = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !started.get() {
            assert!(
                tokio::time::Instant::now() <= wait,
                "the sandbox command did not start"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(fixture.spaces.tree("j", "check-aborted").exists());
        handle.abort();
        let _ = handle.await;

        let tree = fixture.spaces.tree("j", "check-aborted");
        let metadata = fixture
            .spaces
            .repo("j")
            .join("worktrees")
            .join("check-aborted");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tree.exists() || metadata.exists() {
            assert!(
                tokio::time::Instant::now() <= deadline,
                "the detached checkout was not removed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn test_passing_check_in_the_sandbox() {
    if !sandbox_available() {
        return;
    }
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        fs::write(fixture.tree.join("app.py"), "x = 2\n").expect("write app.py");
        let task = task(json!({
            "validation": [{
                "run": "python3 -c 'import app; assert app.x == 2; print(\"1 passed\")'",
                "must_match": "1 passed"
            }]
        }));
        let gate = gate(&fixture, Rc::new(SandboxSupply), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(report.passed, "{report:?}");
        assert!(report.violations.is_empty());
        assert_eq!(report.commands.len(), 1);
        assert_eq!(report.commands[0].exit_code, 0);
        assert!(report.commands[0].passed);
        assert!(report.commands[0].output_tail.contains("1 passed"));
        assert!(report.patch_path.is_some());
        assert!(!fixture.spaces.tree("j", "check-a1").exists());
    })
    .await;
}

#[tokio::test]
async fn test_passing_check_with_real_supplies() {
    if !sandbox_available() {
        return;
    }
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        fs::write(fixture.tree.join("app.py"), "x = 2\n").expect("write app.py");
        let (_config, mut settings) = base::settings_fixture();
        settings.root = fixture._tmp.path().join("settings");
        settings.slice = base::slice();
        settings.packages = Registries::default();
        let supply: Rc<dyn SupplyRunner> = Rc::new(Supplies::new(&settings, None, None));
        let task = task(json!({
            "validation": [{
                "run": "python3 -c 'import app; assert app.x == 2; print(\"1 passed\")'",
                "must_match": "^1 passed$"
            }]
        }));
        let gate = gate(&fixture, supply, None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(report.passed, "{report:?}");
        assert_eq!(report.commands.len(), 1);
        assert_eq!(report.commands[0].exit_code, 0);
        assert!(report.commands[0].passed);
    })
    .await;
}

#[tokio::test]
async fn test_failing_check_in_the_sandbox() {
    if !sandbox_available() {
        return;
    }
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        fs::write(fixture.tree.join("app.py"), "x = 3\n").expect("write app.py");
        let task = task(json!({
            "validation": [
                {"run": "python3 -c 'import app; assert app.x == 2'"},
                {"run": "echo should-not-run"}
            ]
        }));
        let gate = gate(&fixture, Rc::new(SandboxSupply), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(!report.passed);
        assert!(report.violations.is_empty());
        assert_eq!(report.commands.len(), 1);
        assert_ne!(report.commands[0].exit_code, 0);
        assert!(!report.commands[0].passed);
        assert!(
            report.commands[0].output_tail.contains("AssertionError"),
            "{}",
            report.commands[0].output_tail
        );
        assert!(report.patch_path.is_some());
        assert!(!fixture.spaces.tree("j", "check-a1").exists());
    })
    .await;
}

#[tokio::test]
async fn test_exit_code_zero_without_evidence_does_not_pass() {
    if !sandbox_available() {
        return;
    }
    local(async {
        let _serial = serial().await;
        let fixture = workspace(&[("app.py", "x = 1\n")]).await;
        fs::write(fixture.tree.join("app.py"), "x = 2\n").expect("write app.py");
        let task = task(json!({
            "validation": [{"run": "true", "must_match": "1 passed"}]
        }));
        let gate = gate(&fixture, Rc::new(SandboxSupply), None);
        let report = gate
            .judge(&job(), &task, "a1", None, CancellationToken::new())
            .await
            .expect("judge");

        assert!(!report.passed);
        assert!(report.commit.is_some());
        assert!(report.violations.is_empty());
        assert_eq!(report.commands.len(), 1);
        assert_eq!(report.commands[0].exit_code, 0);
        assert!(!report.commands[0].passed);
        assert_eq!(
            report.commands[0].output_tail,
            "\n[the output does not contain the required evidence: 1 passed]"
        );
        assert!(!fixture.spaces.tree("j", "check-a1").exists());
    })
    .await;
}
