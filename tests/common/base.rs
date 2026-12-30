use std::collections::HashMap;
use std::env;
use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::rc::Rc;

use tempfile::TempDir;

use ai_council::config::{OrderedMap, ProviderConfig, Settings, load};
use ai_council::db::Database;
use ai_council::models::{
    AgentDef, DataPolicy, Invalid, Job, Role, TaskGraph, parse,
};
use ai_council::orchestrator::store::{StoreError, TaskStore, job_from};
use ai_council::security::policy::Reach;
use serde_json::{Value as JsonValue, json};

/// The slice an office stops when it starts; keeps leftover scopes of one test run apart.
pub fn slice() -> String {
    format!("aictest{}.slice", std::process::id())
}

/// Put together here, so that this file itself can be shown to everybody.
pub const KEY: &str = concat!("AKIA", "ABCDEFGH", "ABCDEFGH");

pub const PRIVATE: (&str, &str) = (
    concat!("-----BEGIN ", "PRIVATE ", "KEY-----"),
    concat!("-----END ", "PRIVATE ", "KEY-----"),
);

/// What git takes the person for, whoever runs the tests.
pub fn write_gitconfig(folder: &Path) -> PathBuf {
    let path = folder.join("gitconfig");
    fs::write(&path, "[user]\n\tname = Lea\n\temail = lea@example.org\n").expect("write gitconfig");
    path
}

/// Writes a gitconfig for the test person and points `GIT_CONFIG_GLOBAL` at it.
pub fn use_test_person(folder: &Path) -> PathBuf {
    let path = write_gitconfig(folder);
    // SAFETY: meant to be called once before tests spawn git; tests that use it
    // run in a fresh test binary.
    unsafe {
        env::set_var("GIT_CONFIG_GLOBAL", &path);
    }
    path
}

pub fn which(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for folder in env::split_paths(&path) {
        let candidate = if folder.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            folder.join(program)
        };
        if executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn find_opencode() -> Option<PathBuf> {
    let found = which("opencode").or_else(|| {
        let home = env::var_os("HOME").map(PathBuf::from)?;
        Some(home.join(".opencode").join("bin").join("opencode"))
    })?;
    let path = found.canonicalize().unwrap_or(found);
    path.is_file().then_some(path)
}

pub fn missing_tools() -> Vec<&'static str> {
    ["bwrap", "systemd-run", "prlimit", "setpriv", "openssl"]
        .into_iter()
        .filter(|tool| which(tool).is_none())
        .collect()
}

pub fn user_session_available() -> bool {
    env::var_os("XDG_RUNTIME_DIR").is_some()
}

pub fn sandbox_available() -> bool {
    missing_tools().is_empty() && user_session_available()
}

pub fn opencode_available() -> bool {
    find_opencode().is_some() && sandbox_available()
}

pub fn documents_available() -> bool {
    sandbox_available() && which("pdftotext").is_some()
}

pub fn git_output(folder: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(folder)
        .output()
        .expect("run git")
}

pub fn git(folder: &Path, args: &[&str]) -> String {
    let output = git_output(folder, args);
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Runs `git init -qb main`, adds the files and makes the first commit.
pub fn init_repo(folder: &Path, files: &[(&str, &str)]) -> PathBuf {
    fs::create_dir_all(folder).expect("create repository folder");
    for (name, text) in files {
        let path = folder.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent folder");
        }
        fs::write(path, text).expect("write repository file");
    }
    git(folder, &["init", "-qb", "main"]);
    git(folder, &["add", "-A"]);
    git(
        folder,
        &[
            "-c",
            "user.name=u",
            "-c",
            "user.email=u@x",
            "commit",
            "-qm",
            "1",
            "--allow-empty",
        ],
    );
    folder.to_path_buf()
}

pub fn temp_repo(files: &[(&str, &str)]) -> TempDir {
    let folder = tempfile::tempdir().expect("create temporary folder");
    init_repo(folder.path(), files);
    folder
}

pub fn reach(provider: &str) -> Reach {
    match provider {
        "fhnw" => Reach::Fhnw,
        "claude" | "codex" => Reach::External,
        other => panic!("no test reach for provider {other}"),
    }
}

/// An agent as tests/conftest.py's `agent` makes it, at the unlimited provider `fhnw`.
pub fn agent(id: &str, role: Role) -> AgentDef {
    agent_for(id, role, "fhnw")
}

pub fn agent_for(id: &str, role: Role, provider: &str) -> AgentDef {
    parse(json!({
        "id": id,
        "role": role.as_str(),
        "provider": provider,
        "model": "m",
        "responsibilities": "x"
    }))
    .expect("valid test agent")
}

/// The agents of tests/conftest.py, in their order.
pub fn agents() -> OrderedMap<AgentDef> {
    let found = [
        ("ada", Role::JuniorDeveloper, "fhnw", true),
        ("ben", Role::JuniorDeveloper, "fhnw", true),
        ("grace", Role::JuniorTester, "fhnw", true),
        ("linus", Role::JuniorDebugger, "fhnw", true),
        ("iris", Role::JuniorReviewer, "fhnw", false),
        ("claude", Role::Architect, "claude", false),
        ("codex", Role::SeniorReviewer, "codex", false),
    ];
    let mut map = OrderedMap::new();
    for (id, role, provider, can_write) in found {
        let mut value = agent_for(id, role, provider);
        value.can_write = can_write;
        map.insert(id.to_string(), value);
    }
    map
}

/// A provider as tests/conftest.py's REACH gives it: fhnw is unlimited, claude and codex are external.
pub fn provider_config(name: &str, max_turns: Option<i64>) -> ProviderConfig {
    let mut value = json!({"kind": "mock", "reach": reach(name).as_str()});
    if let Some(turns) = max_turns {
        value["max_turns"] = json!(turns);
    }
    parse(value).expect("valid test provider")
}

fn toml_string(text: &str) -> String {
    serde_json::to_string(text).expect("serialize string")
}

/// Writes an agent file without its id, which is the file stem.
pub fn write_agent(root: &Path, id: &str, agent: &AgentDef) {
    let mut lines = vec![
        format!("role = {}", toml_string(agent.role.as_str())),
        format!("provider = {}", toml_string(&agent.provider)),
        format!("model = {}", toml_string(&agent.model)),
        format!("responsibilities = {}", toml_string(&agent.responsibilities)),
        format!("can_write = {}", agent.can_write),
        format!("elastic = {}", agent.elastic),
        format!("turn_timeout = {}", agent.turn_timeout),
    ];
    if let Some(effort) = &agent.effort {
        lines.push(format!("effort = {}", toml_string(effort)));
    }
    if !agent.tools.is_empty() {
        let tools: Vec<String> = agent.tools.iter().map(|tool| toml_string(tool)).collect();
        lines.push(format!("tools = [{}]", tools.join(", ")));
    }
    fs::write(root.join("agents").join(format!("{id}.toml")), lines.join("\n") + "\n")
        .expect("write agent file");
}

/// A temporary project root with configuration and the conftest agents.
pub fn config_root() -> TempDir {
    let root = tempfile::tempdir().expect("create temporary project root");
    fs::create_dir_all(root.path().join("config")).expect("create config folder");
    fs::create_dir_all(root.path().join("agents")).expect("create agents folder");
    fs::write(
        root.path().join("config/default.toml"),
        concat!(
            "[providers.fhnw]\nkind = \"mock\"\nreach = \"fhnw\"\n",
            "[providers.claude]\nkind = \"mock\"\nreach = \"external\"\n",
            "[providers.codex]\nkind = \"mock\"\nreach = \"external\"\n",
        ),
    )
    .expect("write default configuration");
    for (id, agent) in agents() {
        write_agent(root.path(), &id, &agent);
    }
    root
}

/// A temporary root and settings with the conftest agents and the three test providers.
pub fn settings_fixture() -> (TempDir, Settings) {
    let root = config_root();
    let mut settings = load(Some(root.path())).expect("load test settings");
    settings.agents = agents();
    (root, settings)
}

/// The source repository used by office tests: `app.py` and `AGENTS.md`.
pub fn source_repo(parent: &Path) -> PathBuf {
    let folder = parent.join("source");
    init_repo(&folder, &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")]);
    folder
}

/// A fresh database in a temporary folder, which keeps its folder alive.
pub fn db() -> (TempDir, Rc<Database>) {
    let folder = tempfile::tempdir().expect("create temporary folder");
    let database =
        Database::open(&folder.path().join("council.db")).expect("open test database");
    (folder, Rc::new(database))
}

pub fn store(db: &Rc<Database>) -> TaskStore {
    TaskStore::new(Rc::clone(db))
}

/// tests/conftest.py's `make_job`.
pub fn make_job(
    store: &TaskStore,
    policy: DataPolicy,
    eligible: bool,
    repo: &str,
) -> Job {
    store
        .create_job(job_from(
            "p",
            "o",
            repo,
            policy,
            eligible,
            false,
            false,
            "balanced",
        ))
        .expect("create test job")
}

/// tests/conftest.py's `job`: external allowed, eligible, `/src/repo`.
pub fn job(store: &TaskStore) -> Job {
    make_job(store, DataPolicy::ExternalAllowed, true, "/src/repo")
}

#[derive(Debug)]
pub enum AddError {
    Invalid(Invalid),
    Store(StoreError),
}

impl fmt::Display for AddError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddError::Invalid(error) => error.fmt(formatter),
            AddError::Store(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for AddError {}

impl From<Invalid> for AddError {
    fn from(error: Invalid) -> Self {
        Self::Invalid(error)
    }
}

impl From<StoreError> for AddError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// tests/conftest.py's `add`: `add(store, job, &["a"], &[("b", json!(["a"])), ("c", json!({"risk": "low"}))])`.
pub fn add(
    store: &TaskStore,
    job: &Job,
    names: &[&str],
    specs: &[(&str, JsonValue)],
) -> Result<HashMap<String, String>, AddError> {
    let all_names: Vec<&str> = names
        .iter()
        .copied()
        .chain(specs.iter().map(|(name, _)| *name))
        .collect();
    let mut tasks = Vec::new();
    for name in all_names {
        let value = specs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| json!([]));
        let (deps, mut contract) = match value {
            JsonValue::Array(_) => (value, serde_json::Map::new()),
            JsonValue::Object(mut map) => {
                let deps = map.remove("deps").unwrap_or_else(|| json!([]));
                (deps, map)
            }
            _ => {
                return Err(AddError::Invalid(Invalid {
                    path: ".".to_string(),
                    reason: "a task spec must be a list or an object".to_string(),
                }));
            }
        };
        let priority = contract.remove("priority").unwrap_or_else(|| json!(0));
        let title = contract
            .remove("title")
            .unwrap_or_else(|| JsonValue::String(name.to_string()));
        contract.insert("objective".to_string(), title);
        tasks.push(json!({
            "key": name,
            "depends_on": deps,
            "priority": priority,
            "contract": JsonValue::Object(contract),
        }));
    }
    let graph: TaskGraph = parse(json!({"tasks": tasks}))?;
    Ok(store.submit(&job.id, &graph)?)
}
