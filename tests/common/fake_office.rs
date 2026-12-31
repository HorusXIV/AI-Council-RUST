use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use ai_council::adapters::base::{Adapter, Turn};
use ai_council::config::{Computer, OrderedMap, Settings, Timing};
use ai_council::db::Database;
use ai_council::models::{
    parse, AgentDef, DataPolicy, Gauge, Job, Mode, Outcome, Task, TaskGraph, TurnResult, Usage,
};
use ai_council::orchestrator::office::{AdapterMap, Orchestrator};
use ai_council::orchestrator::store::TaskStore;
use ai_council::orchestrator::store::job_from;
use ai_council::security::sandbox::{Completed, Sandbox};
use ai_council::security::supplies::SuppliesError;
use ai_council::validation::gate::{Gate, SupplyRunner};
use async_trait::async_trait;
use crate::common::base;
use crate::common::fake_github::Hub;
use futures_util::future::LocalBoxFuture;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

/// Keep socket paths short enough for sockaddr_un.
pub fn office_root() -> tempfile::TempDir {
    let root = tempfile::Builder::new().prefix("aic-").tempdir_in("/tmp").unwrap();
    fs::create_dir(root.path().join("state")).unwrap();
    root
}

pub fn source(tmp_path: &Path) -> PathBuf {
    let repo = tmp_path.join("source");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("app.py"), "x = 1\n").unwrap();
    fs::write(repo.join("AGENTS.md"), "rules\n").unwrap();
    for args in [
        &["init", "-qb", "main"][..],
        &["add", "-A"][..],
        &["-c", "user.name=u", "-c", "user.email=u@x", "commit", "-qm", "1"][..],
    ] {
        let output = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    repo
}

pub trait SocketRef {
    fn socket_path(&self) -> &Path;
}

impl SocketRef for Path {
    fn socket_path(&self) -> &Path { self }
}

impl SocketRef for PathBuf {
    fn socket_path(&self) -> &Path { self }
}

impl SocketRef for FakeTurn {
    fn socket_path(&self) -> &Path {
        self.office_socket.as_deref().expect("turn has an office socket")
    }
}

impl<T: SocketRef + ?Sized> SocketRef for &T {
    fn socket_path(&self) -> &Path { (**self).socket_path() }
}

pub async fn ask<T: SocketRef>(target: T, command: &str, action: Option<&str>, fields: Value) -> Value {
    let path = target.socket_path().to_path_buf();
    let mut request = if command == "msg" && action == Some("send") {
        json!({"type": "question", "reply_to": null, "ref": [], "observed": false,
               "urgent": false, "wait": false})
    } else {
        json!({})
    };
    request["command"] = json!(command);
    request["action"] = json!(action);
    if let Some(fields) = fields.as_object() {
        request.as_object_mut().unwrap().extend(fields.clone());
    }
    let mut stream = UnixStream::connect(&path).await.unwrap();
    let mut bytes = serde_json::to_vec(&request).unwrap();
    bytes.push(b'\n');
    stream.write_all(&bytes).await.unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    serde_json::from_slice(&reply).unwrap()
}

pub trait WorkspaceRef {
    fn workspace_path(&self) -> &Path;
}

impl WorkspaceRef for Path {
    fn workspace_path(&self) -> &Path { self }
}

impl WorkspaceRef for PathBuf {
    fn workspace_path(&self) -> &Path { self }
}

impl WorkspaceRef for FakeTurn {
    fn workspace_path(&self) -> &Path { &self.workspace }
}

impl<T: WorkspaceRef + ?Sized> WorkspaceRef for &T {
    fn workspace_path(&self) -> &Path { (**self).workspace_path() }
}

pub fn write<T: WorkspaceRef>(target: T, name: &str, text: &str) {
    let path = target.workspace_path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub async fn until(mut condition: impl FnMut() -> bool, seconds: f64) {
    tokio::time::timeout(Duration::from_secs_f64(seconds), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("office condition timed out");
}

pub fn integration(office: &Orchestrator, job_id: &str, name: &str) -> Option<String> {
    let path = office.workspaces.tree(job_id, "integration").join(name);
    match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("reading {}: {error}", path.display()),
    }
}

#[derive(Clone)]
pub struct FakeTurn {
    pub attempt_id: String,
    pub job: Job,
    pub task: Task,
    pub agent: AgentDef,
    pub prompt: String,
    pub workspace: PathBuf,
    pub writable: bool,
    pub git_dir: PathBuf,
    pub home: PathBuf,
    pub run_dir: PathBuf,
    pub log: PathBuf,
    pub timeout: f64,
    pub session_id: Option<String>,
    pub office_socket: Option<PathBuf>,
    pub schema: Option<Value>,
    pub used: Usage,
    pub objection: Rc<dyn Fn() -> Option<String>>,
}

impl FakeTurn {
    /// Why the provider must not be asked again, before every call.
    pub fn objection(&self) -> Option<String> {
        (self.objection)()
    }
}

impl From<&Turn> for FakeTurn {
    fn from(turn: &Turn) -> Self {
        Self {
            attempt_id: turn.attempt_id.clone(),
            job: turn.job.clone(),
            task: turn.task.clone(),
            agent: turn.agent.clone(),
            prompt: turn.prompt.clone(),
            workspace: turn.workspace.clone(),
            writable: turn.writable,
            git_dir: turn.git_dir.clone(),
            home: turn.home.clone(),
            run_dir: turn.run_dir.clone(),
            log: turn.log.clone(),
            timeout: turn.timeout,
            session_id: turn.session_id.clone(),
            office_socket: turn.office_socket.clone(),
            schema: turn.schema.clone(),
            used: turn.used.clone(),
            objection: Rc::clone(&turn.objection),
        }
    }
}

#[derive(Clone)]
pub enum Answer {
    Text(String),
    Result(TurnResult),
}

impl From<&str> for Answer {
    fn from(text: &str) -> Self { Self::Text(text.to_string()) }
}

impl From<String> for Answer {
    fn from(text: String) -> Self { Self::Text(text) }
}

impl From<TurnResult> for Answer {
    fn from(result: TurnResult) -> Self { Self::Result(result) }
}

impl From<()> for Answer {
    fn from(_: ()) -> Self { Self::Text(String::new()) }
}

pub type Behave = Rc<dyn Fn(FakeTurn, Rc<TestOffice>) -> LocalBoxFuture<'static, Result<Answer, String>>>;

pub fn behave<F, Fut>(function: F) -> Behave
where
    F: Fn(FakeTurn, Rc<TestOffice>) -> Fut + 'static,
    Fut: Future<Output = Result<Answer, String>> + 'static,
{
    Rc::new(move |turn, office| Box::pin(function(turn, office)))
}

/// A provider whose agents do what the test says: `behave(turn)` returns text or a TurnResult.
pub struct Fake {
    behave: Behave,
    pub written: bool,
    turns: RefCell<Vec<FakeTurn>>,
    pub now: Cell<i64>,
    pub peak: Cell<usize>,
    pub room: Cell<usize>,
    office: RefCell<Weak<TestOffice>>,
}

impl Fake {
    pub fn new(behave: Behave, written: bool) -> Self {
        Self {
            behave,
            written,
            turns: RefCell::new(Vec::new()),
            now: Cell::new(0),
            peak: Cell::new(0),
            room: Cell::new(4),
            office: RefCell::new(Weak::new()),
        }
    }

    pub fn turns(&self) -> std::cell::Ref<'_, Vec<FakeTurn>> {
        self.turns.borrow()
    }

    pub fn of(&self, agent: &str) -> Vec<FakeTurn> {
        self.turns
            .borrow()
            .iter()
            .filter(|turn| turn.agent.id == agent)
            .cloned()
            .collect()
    }
}

struct RunningNow<'a>(&'a Fake);

impl Drop for RunningNow<'_> {
    fn drop(&mut self) {
        self.0.now.set(self.0.now.get() - 1);
    }
}

#[async_trait(?Send)]
impl Adapter for Fake {
    fn written(&self) -> bool { self.written }

    async fn run(&self, turn: Turn) -> TurnResult {
        let recorded = FakeTurn::from(&turn);
        self.turns.borrow_mut().push(recorded.clone());
        self.now.set(self.now.get() + 1);
        self.peak.set(self.peak.get().max(self.now.get() as usize));
        let _running = RunningNow(self);
        let cancel = turn.cancel.clone();
        let office = self.office.borrow().upgrade();
        let future = match &office {
            Some(office) => (self.behave)(recorded, Rc::clone(office)),
            None => panic!("fake is not attached to an office"),
        };
        tokio::pin!(future);
        let result = tokio::select! {
            _ = cancel.cancelled() => None,
            result = &mut future => Some(result),
        };
        let Some(result) = result else {
            return TurnResult {
                outcome: Outcome::Cancelled,
                text: String::new(),
                structured: None,
                session_id: None,
                usage: Usage::default(),
                detail: String::new(),
                retry_at: None,
            };
        };
        match result {
            Err(error) => panic!("{error}"),
            Ok(Answer::Result(result)) => result,
            Ok(Answer::Text(text)) => TurnResult {
                outcome: Outcome::Ok,
                text,
                structured: None,
                session_id: Some(format!("s-{}-{}", turn.agent.id, turn.task.id)),
                usage: Usage::default(),
                detail: String::new(),
                retry_at: None,
            },
        }
    }

    async fn problems(&self) -> Vec<String> { Vec::new() }

    fn capacity(&self) -> usize { self.room.get() }

    fn gauge(&self) -> Option<Gauge> {
        Some(Gauge {
            limit: self.room.get() as i64,
            in_flight: self.now.get(),
            waiting: 0,
            speed: None,
            normal_speed: None,
        })
    }

    async fn aclose(&self) {}
}

pub struct TestSettings {
    _root: TempDir,
    pub settings: Settings,
}

impl Deref for TestSettings {
    type Target = Settings;
    fn deref(&self) -> &Settings { &self.settings }
}

impl DerefMut for TestSettings {
    fn deref_mut(&mut self) -> &mut Settings { &mut self.settings }
}

pub fn settings() -> TestSettings {
    let root = office_root();
    let (_config, mut settings) = base::settings_fixture();
    settings.root = root.path().to_path_buf();
    settings.slice = base::slice();
    let mut providers = OrderedMap::new();
    for name in ["fhnw", "claude", "codex"] {
        providers.insert(name.to_string(), base::provider_config(name, Some(4)));
    }
    settings.providers = providers;
    settings.timing = Timing {
        lease: 5.0,
        heartbeat: 0.05,
        tick: 0.2,
        premium_batch_window: 0.0,
        premium_batch_size: 5,
        review_batch_window: 45.0,
        review_batch_size: 4,
        message_wait: 3600.0,
    };
    settings.computer = Computer::default();
    settings.agents = base::agents();
    TestSettings { _root: root, settings }
}

/// Load the modes shipped in `config/default.toml`.
pub fn shipped(settings: &mut TestSettings) {
    let path = ai_council::config::project_root()
        .join("config")
        .join("default.toml");
    let text = fs::read_to_string(&path).expect("read shipped default configuration");
    let value: toml::Value =
        toml::from_str(&text).expect("parse shipped default configuration");
    let modes = value
        .get("modes")
        .and_then(toml::Value::as_table)
        .expect("modes table in shipped default configuration");
    let mut found = OrderedMap::new();
    for (name, fields) in modes {
        let json = serde_json::to_value(fields).expect("mode fields as JSON");
        let mode: Mode =
            serde_json::from_value(json).expect("valid mode in shipped default configuration");
        found.insert(name.clone(), mode);
    }
    settings.settings.modes = found;
}

pub struct TestOffice {
    pub office: Rc<Orchestrator>,
    pub fake: Rc<Fake>,
    pub fakes: HashMap<String, Rc<Fake>>,
    pub job: Job,
    pub ids: OrderedMap<String>,
    pub hub: Option<Rc<Hub>>,
}

impl Deref for TestOffice {
    type Target = Orchestrator;
    fn deref(&self) -> &Orchestrator { &self.office }
}

impl TestOffice {
    pub fn integration(&self, name: &str) -> Option<String> {
        integration(&self.office, &self.job.id, name)
    }

    pub fn hub(&self) -> Rc<Hub> {
        Rc::clone(self.hub.as_ref().expect("office has a fake hub"))
    }
}

pub struct StartOptions {
    pub policy: DataPolicy,
    pub eligible: bool,
    pub github: bool,
    pub copilot: bool,
    pub mode: String,
    pub tasks: Vec<(String, Value)>,
    pub native_runner: bool,
    pub max_file_size: Option<i64>,
    pub hub: Option<Rc<Hub>>,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            policy: DataPolicy::ExternalAllowed,
            eligible: true,
            github: false,
            copilot: false,
            mode: "balanced".to_string(),
            tasks: Vec::new(),
            native_runner: false,
            max_file_size: None,
            hub: None,
        }
    }
}

impl StartOptions {
    pub fn new() -> Self { Self::default() }
    pub fn policy(mut self, policy: DataPolicy) -> Self { self.policy = policy; self }
    pub fn eligible(mut self, eligible: bool) -> Self { self.eligible = eligible; self }
    pub fn github(mut self, github: bool) -> Self { self.github = github; self }
    pub fn copilot(mut self, copilot: bool) -> Self { self.copilot = copilot; self }
    pub fn mode(mut self, mode: &str) -> Self { self.mode = mode.to_string(); self }
    pub fn native_runner(mut self) -> Self { self.native_runner = true; self }
    pub fn max_file_size(mut self, limit: i64) -> Self { self.max_file_size = Some(limit); self }
    pub fn hub(mut self, hub: Rc<Hub>) -> Self { self.hub = Some(hub); self }
    pub fn task(mut self, key: impl Into<String>, spec: Value) -> Self {
        self.tasks.push((key.into(), spec));
        self
    }
}

struct NativeRunner;

#[async_trait(?Send)]
impl SupplyRunner for NativeRunner {
    async fn run(
        &self,
        box_: &Sandbox,
        command: &[String],
        timeout: f64,
        _log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        let started = Instant::now();
        if command.is_empty() {
            return Ok(Completed {
                exit_code: 0,
                output: String::new(),
                seconds: 0.0,
                timed_out: false,
                truncated: false,
                unreachable: Vec::new(),
            });
        }
        let mut process = tokio::process::Command::new(&command[0]);
        process
            .args(&command[1..])
            .current_dir(&box_.workspace)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let child = process.spawn()?;
        let waited = tokio::select! {
            _ = cancel.cancelled() => {
                return Ok(Completed {
                    exit_code: -1,
                    output: String::new(),
                    seconds: started.elapsed().as_secs_f64(),
                    timed_out: false,
                    truncated: false,
                    unreachable: Vec::new(),
                });
            }
            result = tokio::time::timeout(Duration::from_secs_f64(timeout.max(0.0)), child.wait_with_output()) => result,
        };
        let (exit_code, mut output, timed_out) = match waited {
            Err(_) => (-1, String::new(), true),
            Ok(Err(error)) => return Err(SuppliesError::Io(error)),
            Ok(Ok(done)) => {
                let mut text = String::from_utf8_lossy(&done.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&done.stderr));
                (done.status.code().unwrap_or(-1) as i64, text, false)
            }
        };
        if output.len() > 100_000 {
            output.truncate(100_000);
        }
        Ok(Completed {
            exit_code,
            output,
            seconds: started.elapsed().as_secs_f64(),
            timed_out,
            truncated: false,
            unreachable: Vec::new(),
        })
    }
}

fn fakes_for(behave: &Behave) -> HashMap<String, Rc<Fake>> {
    let mut fakes = HashMap::new();
    for (name, written) in [("fhnw", false), ("claude", true), ("codex", true)] {
        fakes.insert(name.to_string(), Rc::new(Fake::new(Rc::clone(behave), written)));
    }
    fakes
}

fn adapter_map(fakes: &HashMap<String, Rc<Fake>>) -> AdapterMap {
    let mut adapters = AdapterMap::new();
    for name in ["fhnw", "claude", "codex"] {
        let fake = Rc::clone(fakes.get(name).expect("fake provider"));
        adapters.insert(name.to_string(), fake as Rc<dyn Adapter>);
    }
    adapters
}

fn make_office(settings: &Settings, behave: Behave, options: &StartOptions) -> (Rc<Orchestrator>, HashMap<String, Rc<Fake>>) {
    let fakes = fakes_for(&behave);
    let made = fakes.clone();
    let rc_settings = Rc::new(settings.clone());
    let database = Rc::new(Database::open(&rc_settings.database()).expect("open office database"));
    let github = options.hub.as_ref().map(|hub| Rc::clone(hub) as Rc<dyn ai_council::orchestrator::pull_requests::GitHubApi>);
    let mut office = Orchestrator::new_with_github(
        rc_settings,
        database,
        options.max_file_size,
        None,
        github,
        move |_| adapter_map(&made),
    );
    *office.pressure_fn.borrow_mut() = Rc::new(|_, _| Ok(None));
    if options.native_runner {
        let unique = Rc::get_mut(&mut office).expect("unique office before use");
        let gate = Gate::new(
            Rc::clone(&unique.workspaces),
            unique.settings.artifacts(),
            Rc::clone(&unique.builds),
            unique.settings.sandbox.clone(),
            Rc::new(NativeRunner) as Rc<dyn SupplyRunner>,
            None,
        );
        unique.gate = Rc::new(gate);
    }
    (office, fakes)
}

fn task_graph(tasks: &[(String, Value)]) -> TaskGraph {
    let mut specs = Vec::new();
    for (key, value) in tasks {
        let (deps, mut contract) = match value {
            Value::Array(_) => (value.clone(), serde_json::Map::new()),
            Value::Object(map) => {
                let mut map = map.clone();
                let deps = map.remove("deps").unwrap_or_else(|| json!([]));
                (deps, map)
            }
            _ => (json!([]), serde_json::Map::new()),
        };
        let objective = contract
            .remove("objective")
            .unwrap_or_else(|| json!(key));
        let mut full = serde_json::Map::new();
        full.insert("objective".to_string(), objective);
        full.insert("risk".to_string(), json!("low"));
        for (name, entry) in contract {
            full.insert(name, entry);
        }
        specs.push(json!({
            "key": key,
            "depends_on": deps,
            "contract": Value::Object(full),
        }));
    }
    parse(json!({"tasks": specs})).expect("valid task graph")
}

pub async fn start(
    settings: &TestSettings,
    source: &Path,
    behave: Behave,
    options: StartOptions,
) -> Rc<TestOffice> {
    let (office, fakes) = make_office(settings, behave, &options);
    let store = TaskStore::new(Rc::clone(&office.db));
    let mut job = store
        .create_job(job_from(
            "p",
            "o",
            source.to_string_lossy().as_ref(),
            options.policy,
            options.eligible,
            options.github,
            options.copilot,
            &options.mode,
        ))
        .expect("create job");
    job.base_commit = office
        .workspaces
        .create(&job.id, source)
        .await
        .expect("create workspace");
    office
        .db
        .execute(
            "UPDATE jobs SET base_commit = ? WHERE id = ?",
            &[&job.base_commit, &job.id],
        )
        .expect("store base commit");
    let graph = task_graph(&options.tasks);
    let ids = store.submit(&job.id, &graph).expect("submit tasks");
    let fake = Rc::clone(fakes.get("fhnw").expect("fhnw fake"));
    let made = Rc::new(TestOffice {
        office,
        fake,
        fakes,
        job,
        ids,
        hub: options.hub,
    });
    for fake in made.fakes.values() {
        *fake.office.borrow_mut() = Rc::downgrade(&made);
    }
    made
}

pub async fn reopen(
    settings: &TestSettings,
    behave: Behave,
    job: Job,
    ids: OrderedMap<String>,
) -> Rc<TestOffice> {
    let options = StartOptions::default();
    let (office, fakes) = make_office(settings, behave, &options);
    let fake = Rc::clone(fakes.get("fhnw").expect("fhnw fake"));
    let made = Rc::new(TestOffice {
        office,
        fake,
        fakes,
        job,
        ids,
        hub: options.hub,
    });
    for fake in made.fakes.values() {
        *fake.office.borrow_mut() = Rc::downgrade(&made);
    }
    made
}

/// An office without providers or jobs, as tests make it for a second run over the same database.
pub fn empty_office(settings: &TestSettings) -> Rc<Orchestrator> {
    let rc_settings = Rc::new(settings.settings.clone());
    let database = Rc::new(Database::open(&rc_settings.database()).expect("open office database"));
    let office = Orchestrator::new(rc_settings, database, |_| AdapterMap::new());
    *office.pressure_fn.borrow_mut() = Rc::new(|_, _| Ok(None));
    office
}

pub async fn settle(office: &Rc<TestOffice>) -> HashMap<String, Task> {
    settle_for(office, 20.0).await
}

pub async fn settle_try(office: &Rc<TestOffice>, seconds: f64) -> Result<HashMap<String, Task>, String> {
    let run = office.office.run(true);
    match tokio::time::timeout(Duration::from_secs_f64(seconds), run).await {
        Err(_) => return Err("office did not settle".to_string()),
        Ok(Err(error)) => return Err(format!("office run failed: {error}")),
        Ok(Ok(())) => {}
    }
    let mut ended = HashMap::new();
    for (key, id) in &office.ids {
        ended.insert(key.clone(), office.store.get(id).expect("task state"));
    }
    Ok(ended)
}

pub async fn settle_for(office: &Rc<TestOffice>, seconds: f64) -> HashMap<String, Task> {
    settle_try(office, seconds).await.expect("office did not settle")
}

pub async fn running<F, Fut>(office: &Rc<TestOffice>, body: F)
where
    F: FnOnce(Rc<TestOffice>) -> Fut,
    Fut: Future<Output = ()> + 'static,
{
    let run = {
        let office = Rc::clone(office);
        tokio::task::spawn_local(async move { office.office.run(false).await })
    };
    body(Rc::clone(office)).await;
    office.office.stop();
    match tokio::time::timeout(Duration::from_secs(10), run).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(error))) => panic!("office run failed: {error}"),
        Ok(Err(error)) => panic!("office task failed: {error}"),
        Err(_) => panic!("office did not stop"),
    }
}
