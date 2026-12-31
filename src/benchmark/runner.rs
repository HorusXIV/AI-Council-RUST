//! Python module: `benchmark/runner.py`.
//!
//! Runs the benchmark in an office of its own below `state/bench`, so that nothing of it mixes with real jobs.

use std::borrow::Borrow;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::adapters::registry::default_adapters;
use crate::benchmark::results::{self, Result as BenchResult};
use crate::benchmark::tasks::{BenchTask, project};
use crate::config::{OrderedMap, Settings};
use crate::db::{Database, DbError};
use crate::metrics::{self, MetricsError};
use crate::models::{
    now, Budget, DataPolicy, JobState, Level, Mode, ReviewNeed, Role, TaskContract, TaskGraph,
    TaskKind, TaskSpec, TaskState, ValidationCommand,
};
use crate::orchestrator::office::{
    self, is_open, AdapterFactory, OfficeError, Orchestrator, MISTAKE, MOVING,
};
use crate::orchestrator::store::{job_from, StoreError};
use crate::security::policy::Reach;
use crate::security::sandbox::{self, Sandbox, SandboxUnavailable};
use crate::security::tools::{check_tools, ToolsRefused};
use crate::workspace::{GitError, WorkspaceError};

pub const HIDDEN: &str = "hidden_tests";
pub const JUDGE: &str = "python -m pytest -q --tb=short -p no:cacheprovider hidden_tests";
pub const LOOK_EVERY: f64 = 1.0;

/// The benchmark cannot go on now. What is finished is kept, so it can be started again later.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Interrupted(pub String);

impl Interrupted {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error(transparent)]
    Interrupted(#[from] Interrupted),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Office(#[from] OfficeError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Metrics(#[from] MetricsError),
    #[error(transparent)]
    Sandbox(#[from] SandboxUnavailable),
    #[error(transparent)]
    Tools(#[from] ToolsRefused),
    #[error("{0}")]
    Invalid(String),
}

impl RunnerError {
    pub fn is_interrupted(&self) -> bool {
        matches!(self, Self::Interrupted(_))
    }
}

impl From<String> for RunnerError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

/// The name used by callers that prefer to mention the benchmark.
pub type BenchmarkError = RunnerError;

/// Another name for the same error type.
pub type Error = RunnerError;

/// One way to work. Whatever it is, the same checks decide what counts as finished.
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub name: String,
    pub about: String,
    pub mode: Mode,
    pub attempts: i64,
    /// agents may ask each other and split work
    pub together: bool,
    /// a premium agent plans first
    pub plan: bool,
}

impl Setup {
    pub fn new(name: impl Into<String>, about: impl Into<String>, mode: Mode) -> Self {
        Self {
            name: name.into(),
            about: about.into(),
            mode,
            attempts: 3,
            together: true,
            plan: false,
        }
    }

    pub fn attempts(mut self, attempts: i64) -> Self {
        self.attempts = attempts;
        self
    }

    pub fn together(mut self, together: bool) -> Self {
        self.together = together;
        self
    }

    pub fn plan(mut self, plan: bool) -> Self {
        self.plan = plan;
        self
    }

    pub fn premium(&self) -> bool {
        self.plan
    }
}

/// Like `_mode` in the reference: low and medium need `review`, high always needs a premium review.
pub fn mode(review: ReviewNeed, advice: bool) -> Mode {
    Mode {
        low: review,
        medium: review,
        high: ReviewNeed::Premium,
        advice,
        accept: false,
        rescues: 0,
        restarts: 0,
        rounds: None,
        alone: false,
        plan: false,
    }
}

pub static SETUPS: LazyLock<OrderedMap<Setup>> = LazyLock::new(|| {
    let mut found = OrderedMap::new();
    for setup in [
        Setup {
            name: "junior".to_string(),
            about: "one junior alone, once".to_string(),
            mode: mode(ReviewNeed::None, false),
            attempts: 1,
            together: false,
            plan: false,
        },
        Setup {
            name: "office".to_string(),
            about: "juniors who ask each other and check each other's work".to_string(),
            mode: mode(ReviewNeed::Peer, false),
            attempts: 3,
            together: true,
            plan: false,
        },
        Setup {
            name: "planned".to_string(),
            about: "a premium agent plans and helps, juniors do the work".to_string(),
            mode: mode(ReviewNeed::Peer, true),
            attempts: 3,
            together: true,
            plan: true,
        },
    ] {
        found.insert(setup.name.clone(), setup);
    }
    found
});

pub fn graph(task: &BenchTask, setup: &Setup) -> TaskGraph {
    let budget = Budget::default();
    let contract = TaskContract {
        objective: task.objective.clone(),
        specification: task.specification.clone(),
        kind: if setup.plan {
            TaskKind::Plan
        } else {
            TaskKind::Implement
        },
        change: None,
        role: if setup.plan {
            Role::Architect
        } else {
            Role::JuniorDeveloper
        },
        agent: None,
        permitted_paths: task.paths.clone(),
        acceptance_paths: Vec::new(),
        validation: vec![ValidationCommand {
            run: task.check.clone(),
            timeout: 300,
            must_match: None,
        }],
        acceptance_criteria: Vec::new(),
        required_artifacts: Vec::new(),
        complexity: Level::Low,
        risk: Level::Medium,
        data_policy: DataPolicy::Unset,
        deadline: None,
        budget: Budget {
            max_attempts: setup.attempts,
            junior_messages: if setup.together {
                budget.junior_messages
            } else {
                0
            },
            max_children: if setup.together {
                budget.max_children
            } else {
                0
            },
            ..budget
        },
    };
    TaskGraph {
        tasks: vec![TaskSpec {
            key: "main".to_string(),
            depends_on: Vec::new(),
            priority: 0,
            contract,
        }],
    }
}

/// The same agents and limits in another folder. Without a setup that needs them, premium providers are off.
pub fn own_office<I>(settings: &Settings, setups: I) -> Settings
where
    I: IntoIterator,
    I::Item: Borrow<Setup>,
{
    let setups: Vec<Setup> = setups
        .into_iter()
        .map(|setup| setup.borrow().clone())
        .collect();
    let premium = setups.iter().any(Setup::premium);
    let mut providers: OrderedMap<_> = OrderedMap::new();
    for (name, provider) in settings.providers.iter() {
        if provider.reach != Reach::External || premium {
            providers.insert(name.clone(), provider.clone());
        }
    }
    let mut modes = OrderedMap::new();
    for setup in &setups {
        modes.insert(setup.name.clone(), setup.mode.clone());
    }
    let first = setups
        .first()
        .map(|setup| setup.name.clone())
        .expect("at least one setup");
    let agents: OrderedMap<_> = settings
        .agents
        .iter()
        .filter(|(_, agent)| providers.contains_key(&agent.provider))
        .map(|(id, agent)| (id.clone(), agent.clone()))
        .collect();
    let base_slice = settings
        .slice
        .strip_suffix(".slice")
        .unwrap_or(&settings.slice);
    let mut own = settings.clone();
    own.root = settings.root.join("state").join("bench");
    own.modes = modes;
    own.mode = first;
    own.slice = format!("{base_slice}benchmark.slice");
    own.providers = providers;
    own.agents = agents;
    own
}

fn which(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for folder in env::split_paths(&path) {
        let candidate = if folder.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            folder.join(program)
        };
        if fs::metadata(&candidate)
            .map(|meta| meta.is_file() && {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            })
            .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

fn python_prefix() -> Option<PathBuf> {
    if let Some(prefix) = env::var_os("VIRTUAL_ENV") {
        let prefix = PathBuf::from(prefix);
        if prefix.is_dir() {
            return Some(prefix);
        }
    }
    let program = which("python").or_else(|| which("python3"))?;
    let absolute = if program.is_absolute() {
        program
    } else {
        env::current_dir().ok()?.join(program)
    };
    let bin = absolute.parent()?;
    bin.parent().map(Path::to_path_buf)
}

/// The Python that runs this, with its pytest, as tools for a sandbox.
///
/// Rust has no `sys.prefix`, so the prefix is taken from `VIRTUAL_ENV` or from the `python`/`python3` on `PATH`.
pub fn own_python() -> Vec<String> {
    let prefix = python_prefix().unwrap_or_else(|| PathBuf::from("/usr"));
    let first = check_tools(&prefix, None).expect("the Python prefix can be shown to a sandbox");
    let mut folders = vec![first.clone()];
    let python = first.join("bin").join("python");
    if let Ok(meta) = fs::symlink_metadata(&python) {
        if meta.file_type().is_symlink() {
            if let Ok(target) = fs::read_link(&python) {
                if target.is_absolute() {
                    if let Some(home) = target.parent().and_then(Path::parent) {
                        if !home.starts_with("/usr") {
                            check_tools(home, None)
                                .expect("the Python home can be shown to a sandbox");
                            // under exactly this name, because that is where the virtualenv looks for it
                            folders.push(home.to_path_buf());
                        }
                    }
                }
            }
        }
    }
    folders
        .into_iter()
        .map(|folder| folder.to_string_lossy().into_owned())
        .collect()
}

pub type Say = Rc<dyn Fn(&str)>;

pub struct BenchmarkOptions {
    pub make_adapters: AdapterFactory,
    pub tools: Option<Vec<String>>,
    pub limit: f64,
}

impl Default for BenchmarkOptions {
    fn default() -> Self {
        let make_adapters: AdapterFactory =
            Rc::new(|office: &Orchestrator| default_adapters(office));
        Self {
            make_adapters,
            tools: None,
            limit: 3600.0,
        }
    }
}

#[derive(Clone)]
pub struct Benchmark {
    pub settings: Rc<Settings>,
    pub setups: Vec<Setup>,
    pub file: PathBuf,
    pub say: Say,
    pub make_adapters: AdapterFactory,
    pub limit: f64,
    /// not `run_dir`, which an office empties when it starts
    pub work: PathBuf,
    /// the office has only one login at each provider
    pub logins: PathBuf,
    pub tools: Vec<String>,
    /// Tests lower this instead of waiting a second between looks.
    pub look_every: f64,
}

/// Anything that points at the settings of a person, such as `&settings`, an `Rc<Settings>`, or a test wrapper.
pub trait SettingsRef {
    fn as_settings(&self) -> &Settings;
}

impl SettingsRef for Settings {
    fn as_settings(&self) -> &Settings {
        self
    }
}

impl<T: std::ops::Deref<Target = Settings> + ?Sized> SettingsRef for T {
    fn as_settings(&self) -> &Settings {
        self
    }
}

impl<T: std::ops::Deref<Target = Settings> + ?Sized> SettingsRef for &T {
    fn as_settings(&self) -> &Settings {
        &**self
    }
}

impl Benchmark {
    pub fn new<S, I>(
        settings: S,
        setups: I,
        file: impl Into<PathBuf>,
        say: Say,
        options: BenchmarkOptions,
    ) -> Self
    where
        S: SettingsRef,
        I: IntoIterator,
        I::Item: Borrow<Setup>,
    {
        let original = settings.as_settings();
        let setups: Vec<Setup> = setups.into_iter().map(|setup| setup.borrow().clone()).collect();
        let own = own_office(original, &setups);
        let logins = original.root.join("state").join("logins");
        let work = own.root.join("work");
        let tools = options
            .tools
            .filter(|tools| !tools.is_empty())
            .unwrap_or_else(own_python);
        Self {
            settings: Rc::new(own),
            setups,
            file: file.into(),
            say,
            make_adapters: options.make_adapters,
            limit: options.limit,
            work,
            logins,
            tools,
            look_every: LOOK_EVERY,
        }
    }

    pub async fn run<I, T>(
        &self,
        tasks: I,
        repeat: i64,
        at_once: usize,
    ) -> Result<(), RunnerError>
    where
        I: IntoIterator<Item = T>,
        T: Borrow<BenchTask>,
    {
        let tasks: Vec<BenchTask> = tasks
            .into_iter()
            .map(|task| task.borrow().clone())
            .collect();
        let known: BTreeSet<(String, String, i64)> = results::read(&self.file)?
            .into_iter()
            .map(|result| (result.task, result.setup, result.run))
            .collect();
        let mut todo: Vec<(BenchTask, Setup, i64)> = Vec::new();
        for n in 1..=repeat {
            for task in &tasks {
                for setup in &self.setups {
                    if !known.contains(&(task.name.clone(), setup.name.clone(), n)) {
                        todo.push((task.clone(), setup.clone(), n));
                    }
                }
            }
        }
        (self.say)(&format!(
            "{} runs to do, {} are already in {}.",
            todo.len(),
            known.len(),
            self.file.display()
        ));
        if todo.is_empty() {
            return Ok(());
        }
        if is_open(&self.settings) {
            return Err(Interrupted::new("another benchmark is running").into());
        }
        self.start_empty()?;

        let settings = Rc::clone(&self.settings);
        let database = Rc::new(Database::open(&settings.database())?);
        let make_adapters = Rc::clone(&self.make_adapters);
        let office = Orchestrator::new(Rc::clone(&settings), database, move |office| {
            make_adapters(office)
        });

        let room = Arc::new(Semaphore::new(at_once));
        let left = Rc::new(Cell::new(todo.len()));
        let cancel = CancellationToken::new();

        let working = {
            let office = Rc::clone(&office);
            let cancel = cancel.clone();
            tokio::task::spawn_local(async move {
                let result = office.run(false).await;
                cancel.cancel();
                result
            })
        };

        let mut workers = JoinSet::new();
        for (task, setup, n) in todo {
            let bench = self.clone();
            let office = Rc::clone(&office);
            let room = Arc::clone(&room);
            let left = Rc::clone(&left);
            let worker_cancel = cancel.clone();
            workers.spawn_local(async move {
                let permit = tokio::select! {
                    biased;
                    _ = worker_cancel.cancelled() => return Ok(()),
                    permit = Arc::clone(&room).acquire_owned() => match permit {
                        Ok(permit) => permit,
                        Err(_) => return Ok(()),
                    },
                };
                if worker_cancel.is_cancelled() {
                    return Ok(());
                }
                let result = tokio::select! {
                    biased;
                    _ = worker_cancel.cancelled() => return Ok(()),
                    result = bench.work(&office, &task, &setup, n, &worker_cancel) => result,
                };
                drop(permit);
                let result = result?;
                results::append(&bench.file, &result)?;
                let remaining = left.get().saturating_sub(1);
                left.set(remaining);
                let word = if result.solved { "solved" } else { "NOT solved" };
                (bench.say)(&format!(
                    "{}, {}, run {}: {} after {:.0} s. {} left.",
                    task.name, setup.name, n, word, result.seconds, remaining
                ));
                Ok(())
            });
        }

        let mut first_error: Option<RunnerError> = None;
        while let Some(joined) = workers.join_next().await {
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    cancel.cancel();
                }
                Err(error) if error.is_cancelled() => {}
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(RunnerError::Invalid(error.to_string()));
                    }
                    cancel.cancel();
                }
            }
        }
        office.stop();
        let office_result = working.await;
        if let Some(error) = first_error {
            return Err(error);
        }
        match office_result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(error.into()),
            Err(error) => return Err(RunnerError::Invalid(error.to_string())),
        }
        if left.get() > 0 {
            return Err(Interrupted::new("the office has closed").into());
        }
        Ok(())
    }

    /// Remove what a run that was interrupted has left. The results are elsewhere.
    fn start_empty(&self) -> Result<(), RunnerError> {
        remove_ignore(&self.settings.worktrees());
        remove_ignore(&self.settings.root.join("state"));
        let logins = self.settings.root.join("state").join("logins");
        if let Some(parent) = logins.parent() {
            fs::create_dir_all(parent)?;
        }
        symlink(&self.logins, &logins)?;
        remove_ignore(&self.work);
        fs::create_dir_all(&self.work)?;
        Ok(())
    }

    async fn work(
        &self,
        office: &Rc<Orchestrator>,
        task: &BenchTask,
        setup: &Setup,
        n: i64,
        cancel: &CancellationToken,
    ) -> Result<BenchResult, RunnerError> {
        let mut job = job_from(
            &task.name,
            &task.title,
            &task.name,
            DataPolicy::ExternalAllowed,
            true,
            false,
            false,
            &setup.name,
        );
        job.tools = self.tools.clone();
        let folder = tempfile::Builder::new().tempdir_in(&self.work)?;
        let source = project(task, &folder.path().join("project")).await?;
        job.base_commit = office.workspaces.create(&job.id, &source).await?;
        let job_id = job.id.clone();
        office.db.tx(|| -> Result<(), RunnerError> {
            office.store.create_job(job)?;
            office.store.submit(&job_id, &graph(task, setup))?;
            Ok(())
        })?;
        drop(folder);
        office.wake();
        let mut solved = false;
        let mut detail = self.end(office, &job_id).await?;
        let delivered = detail.is_empty();
        if delivered {
            let head = office.workspaces.head(&job_id, None).await?;
            let tree = office.workspaces.checkout(&job_id, "judge", &head).await?;
            (solved, detail) = judge(&self.settings, task, &tree, &self.work, &self.tools).await?;
        } else {
            office
                .store
                .cancel_job(&job_id, "the benchmark goes on without it")?;
        }
        let _ = cancel;
        let measured_at = now();
        let metrics = metrics::job_metrics(&office.db, &self.settings, &job_id, measured_at)?;
        let used: Vec<_> = metrics.used.values().collect();
        let models: BTreeSet<&str> = self
            .settings
            .agents
            .values()
            .filter(|agent| metrics.used.contains_key(&agent.provider))
            .map(|agent| agent.model.as_str())
            .collect();
        Ok(BenchResult {
            task: task.name.clone(),
            setup: setup.name.clone(),
            run: n,
            at: now(),
            model: models.into_iter().collect::<Vec<_>>().join(", "),
            solved,
            delivered,
            detail,
            seconds: metrics.seconds,
            repairs: metrics.repairs,
            first_pass: if metrics.checked != 0 {
                Some(metrics.passed_first == metrics.checked)
            } else {
                None
            },
            requests: used.iter().map(|usage| usage.requests).sum(),
            input_tokens: used.iter().map(|usage| usage.input_tokens).sum(),
            output_tokens: used.iter().map(|usage| usage.output_tokens).sum(),
            premium_turns: metrics.premium_turns,
            advice: metrics.advice,
            messages: metrics.messages,
            asked_person: metrics.asked_person,
        })
    }

    /// Wait until nothing more happens to the job without a person. Returns why it is not finished, or "".
    async fn end(&self, office: &Rc<Orchestrator>, job_id: &str) -> Result<String, RunnerError> {
        let started = now();
        let mut quiet = 0;
        while quiet < 3 {
            tokio::time::sleep(Duration::from_secs_f64(self.look_every)).await;
            let state = office.store.job(job_id)?.state;
            if state != JobState::Active {
                return Ok(if state == JobState::Finished {
                    String::new()
                } else {
                    format!("the job is {state}")
                });
            }
            let mut moving_states = MOVING.to_vec();
            moving_states.push(TaskState::Reviewing);
            let moving = office.store.tasks(Some(job_id), &moving_states)?;
            quiet = if moving.is_empty() { quiet + 1 } else { 0 };
            if now() - started > self.limit {
                let mut down = Vec::new();
                for name in self.settings.providers.keys() {
                    if !office.providers.status(name)?.available() {
                        down.push(name.clone());
                    }
                }
                if !down.is_empty() {
                    return Err(Interrupted::new(format!(
                        "{} cannot be used at the moment",
                        down.join(", ")
                    ))
                    .into());
                }
                return Ok(format!(
                    "not finished after {:.0} minutes",
                    self.limit / 60.0
                ));
            }
        }
        let stuck: Vec<_> = office
            .store
            .tasks(Some(job_id), &[])?
            .into_iter()
            .filter(|task| {
                matches!(
                    task.state,
                    TaskState::NeedsHelp | TaskState::NeedsApproval
                )
            })
            .collect();
        if let Some(reason) = stuck
            .iter()
            .map(|task| task.reason.as_str())
            .find(|reason| reason.starts_with(MISTAKE))
        {
            return Err(Interrupted::new(reason).into());
        }
        let lines: Vec<String> = stuck
            .iter()
            .map(|task| format!("{}: {}", task.state, task.reason))
            .collect();
        Ok(if lines.is_empty() {
            "nothing happens any more".to_string()
        } else {
            lines.join("; ")
        })
    }
}

fn remove_ignore(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            let _ = fs::remove_file(path);
        }
        Ok(_) => {
            let _ = fs::remove_dir_all(path);
        }
        Err(_) => {}
    }
}

fn copy_tree(source: &Path, destination: &Path, symlinks: bool, ignore: &[&str]) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    let entries = fs::read_dir(source)?;
    let mut entries: Vec<_> = entries.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        if ignore.iter().any(|ignored| OsStr::new(ignored) == name.as_os_str()) {
            continue;
        }
        let from = entry.path();
        let to = destination.join(&name);
        let meta = fs::symlink_metadata(&from)?;
        if meta.file_type().is_symlink() && symlinks {
            symlink(fs::read_link(&from)?, &to)?;
        } else if fs::metadata(&from)?.is_dir() {
            copy_tree(&from, &to, symlinks, ignore)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn tail_chars(text: &str, count: usize) -> String {
    let text = text.trim();
    let length = text.chars().count();
    if length <= count {
        text.to_string()
    } else {
        text.chars().skip(length - count).collect()
    }
}

/// Whether the hidden tests pass on a copy of the finished work, and the end of what they print if not.
pub async fn judge<S>(
    settings: &Settings,
    task: &BenchTask,
    tree: &Path,
    work: &Path,
    tools: S,
) -> Result<(bool, String), RunnerError>
where
    S: AsRef<[String]>,
{
    let tools = tools.as_ref();
    let folder = tempfile::Builder::new().tempdir_in(work)?;
    let copy = folder.path().join("project");
    copy_tree(tree, &copy, true, &[".git", HIDDEN])?;
    copy_tree(&task.folder.join("hidden"), &copy.join(HIDDEN), false, &[])?;
    let mut box_ = Sandbox::new(copy);
    box_.writable = true;
    box_.tools = tools.to_vec();
    box_.limits = settings.sandbox.clone();
    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        JUDGE.to_string(),
    ];
    let done = sandbox::run(
        &box_,
        &command,
        300.0,
        &settings.slice,
        None,
        CancellationToken::new(),
    )
    .await?;
    // Code under test can end the process with exit code 0 before a single test ran.
    if done.exit_code == 0 && done.output.contains(" passed") {
        return Ok((true, String::new()));
    }
    Ok((
        false,
        if done.timed_out {
            "the hidden tests took too long".to_string()
        } else {
            tail_chars(&done.output, 600)
        },
    ))
}

// Re-exported so callers need not name the office module for the moving states.
pub use office::{MOVING as MOVING_STATES};
