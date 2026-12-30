use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

use ai_council::config::{OrderedMap, ProviderConfig, Settings, load};
use ai_council::models::{AgentDef, Role, parse};
use ai_council::security::policy::Reach;
use serde_json::json;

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
