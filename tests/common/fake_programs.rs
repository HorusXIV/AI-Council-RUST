#![allow(dead_code)]

//! Python module: `tests/integration/fake_programs.py`.
//!
//! Claude and Codex are replaced by a small program that reports what it can see and answers as the test says.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{LazyLock, Mutex, MutexGuard};

use ai_council::adapters::base::{Adapter, Turn};
use ai_council::adapters::written::{Program, WrittenAdapter, WrittenOptions};
use ai_council::config::{ProviderConfig, Settings};
use ai_council::models::{
    parse, Job, Role, Task, TaskContract, TaskKind, TurnResult, Usage,
};
use ai_council::security::sandbox::Limits;
use crate::common::base;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

pub const FAKE: &str = r#"#!/usr/bin/python3
import json, os, pathlib, sys, time
home = pathlib.Path.home()
folder = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR") or os.environ.get("CODEX_HOME")
                      or home / ".gemini/antigravity-cli")
if sys.argv[1:] == ["login", "--no-browser"]:
    (folder / "antigravity-oauth-token").write_text(sys.stdin.readline())
    (folder / "seen.json").write_text(json.dumps({"env": dict(os.environ), "run": os.listdir("/run")}))
    sys.exit(0)
if sys.argv[1:] == ["usage", "--json"]:
    print((folder / "usage.json").read_text())
    sys.exit(int((folder / "code").read_text()) if (folder / "code").exists() else 0)
if sys.argv[1:] == ["auth", "status", "--json"]:
    said = json.loads((folder / "status.json").read_text())
    print("a warning\n", json.dumps(said), "x" * said.get("more", 0), flush=True)
    time.sleep(said.get("sleep", 0))
    sys.exit(said.get("exit", 0))
if sys.argv[1:] == ["app-server"]:
    said = json.loads((folder / "server.json").read_text())
    print("starting")
    ask = json.loads(sys.stdin.readline())
    assert ask["method"] == "initialize" and ask["params"]["clientInfo"]["name"]
    print(json.dumps({"id": ask["id"], "result": {"userAgent": "x"}}), flush=True)
    assert json.loads(sys.stdin.readline()) == {"method": "initialized"}
    ask = json.loads(sys.stdin.readline())
    print(json.dumps({"method": "account/updated", "params": {}}))
    print(json.dumps({"id": ask["id"]} | said[ask["method"]]), flush=True)
    time.sleep(60)
calls = folder / "calls.jsonl"
number = len(calls.read_text().splitlines()) if calls.exists() else 0
answer = json.loads((folder / "answers.json").read_text())[number]
seen = {
    "args": sys.argv[1:], "text": sys.stdin.read(), "env": dict(os.environ), "home": sorted(os.listdir(home)),
    "cwd": os.listdir("."), "root": sorted(os.listdir("/")), "hidden": [p for p in HIDDEN if os.path.exists(p)],
}
seen["run"] = os.listdir("/run")
agents = home / ".gemini/config/agents"
if agents.exists():
    seen["agents"] = {p.name: p.read_text() for p in agents.iterdir()}
    (folder / "conversations").mkdir(exist_ok=True)
    (folder / "conversations" / "c.db").write_text(seen["text"])
    (folder / "summary.db").write_text(seen["text"])
with calls.open("a") as f:
    f.write(json.dumps(seen) + "\n")
names = (".credentials.json", "auth.json", "antigravity-oauth-token", "antigravity-oauth-token-unified")
login = next(folder / name for name in names if (folder / name).exists())
(folder / "new").write_text("renewed")
os.replace(folder / "new", login)
print(answer.get("before", ""))
for event in answer["events"]:
    print(json.dumps(event), flush=True)
time.sleep(answer.get("sleep", 0))
sys.exit(answer.get("exit", 0))
"#;

pub static SUBSCRIPTION: LazyLock<Value> = LazyLock::new(|| {
    json!({"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty"})
});

fn merge(mut value: Value, more: Map<String, Value>) -> Value {
    if let Value::Object(map) = &mut value {
        for (key, item) in more {
            map.insert(key, item);
        }
    }
    value
}

pub fn claude(answer: Value, need: &[&str], tools: &[&str]) -> Value {
    claude_with(answer, need, tools, Map::new())
}

pub fn claude_with(
    answer: Value,
    need: &[&str],
    tools: &[&str],
    more: Map<String, Value>,
) -> Value {
    let mut available: Vec<Value> = vec![json!("StructuredOutput")];
    available.extend(tools.iter().map(|tool| json!(tool)));
    let form = json!({"need_files": need, "answer": answer});
    let result = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "num_turns": 1,
        "structured_output": form,
        "usage": {"input_tokens": 10, "output_tokens": 5},
    });
    merge(
        json!({
            "events": [
                {"type": "system", "subtype": "init", "tools": available},
                result,
            ]
        }),
        more,
    )
}

pub fn codex(answer: Value, need: &[&str]) -> Value {
    codex_with(answer, need, Map::new())
}

pub fn codex_with(answer: Value, need: &[&str], more: Map<String, Value>) -> Value {
    let text = serde_json::to_string(&json!({"need_files": need, "answer": answer}))
        .expect("encode codex answer");
    merge(
        json!({
            "events": [
                {"type": "item.completed", "item": {"type": "agent_message", "text": text}},
                {"type": "turn.completed", "usage": {"input_tokens": 10, "output_tokens": 5}},
            ]
        }),
        more,
    )
}

pub fn antigravity(answer: Value, need: &[&str], used: &[&str]) -> Value {
    antigravity_with(answer, need, used, Map::new())
}

pub fn antigravity_with(
    answer: Value,
    need: &[&str],
    used: &[&str],
    more: Map<String, Value>,
) -> Value {
    let known = json!(["run_command", "read_url_content"]);
    let init = json!({
        "event": "init",
        "init": {"tools": known, "permission_mode": "strict", "agent": "office"},
    });
    let mut events: Vec<Value> = vec![init];
    for name in used {
        events.push(json!({
            "event": "step_update",
            "step_update": {"step_type": "tool", "tool_name": name},
        }));
    }
    let response = serde_json::to_string(&json!({"need_files": need, "answer": answer}))
        .expect("encode antigravity answer");
    let done = json!({
        "status": "SUCCESS",
        "response": response,
        "usage": {"input_tokens": 100, "output_tokens": 20, "total_tokens": 120},
    });
    events.push(json!({"event": "result", "result": done}));
    merge(json!({"events": events}), more)
}

pub fn files(folder: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, found);
            } else if path.is_file() {
                let name = path
                    .strip_prefix(root)
                    .expect("inside folder")
                    .to_string_lossy()
                    .replace('\\', "/");
                found.insert(name, fs::read_to_string(&path).expect("read file"));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(folder, folder, &mut found);
    found
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn restore_env(key: &str, previous: &Option<OsString>) {
    // SAFETY: tests that change the environment hold ENV_LOCK and restore it afterwards.
    unsafe {
        match previous {
            Some(value) => env::set_var(key, value),
            None => env::remove_var(key),
        }
    }
}

pub struct TurnOptions {
    pub timeout: f64,
    pub schema: Option<Value>,
    pub prompt: String,
    pub budget: Option<Value>,
    pub used: Option<Usage>,
    pub objection: Rc<dyn Fn() -> Option<String>>,
    pub kind: TaskKind,
}

impl Default for TurnOptions {
    fn default() -> Self {
        Self {
            timeout: 30.0,
            schema: None,
            prompt: "Question?".to_string(),
            budget: None,
            used: None,
            objection: Turn::no_objection(),
            kind: TaskKind::Review,
        }
    }
}

pub struct Setup {
    _lock: MutexGuard<'static, ()>,
    old_home: Option<OsString>,
    old_path: Option<OsString>,
    old_anthropic: Option<OsString>,
    old_claude_config: Option<OsString>,
    pub root: TempDir,
    pub home: PathBuf,
    pub bin: PathBuf,
    pub logins: PathBuf,
    pub tree: PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        restore_env("HOME", &self.old_home);
        restore_env("PATH", &self.old_path);
        restore_env("ANTHROPIC_API_KEY", &self.old_anthropic);
        restore_env("CLAUDE_CONFIG_DIR", &self.old_claude_config);
    }
}

pub fn setup() -> Setup {
    let lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let old_home = env::var_os("HOME");
    let old_path = env::var_os("PATH");
    let old_anthropic = env::var_os("ANTHROPIC_API_KEY");
    let old_claude_config = env::var_os("CLAUDE_CONFIG_DIR");

    let root = tempfile::tempdir().expect("create temporary folder");
    let base_path = root.path().to_path_buf();
    let home = base_path.join("home");
    let bin = base_path.join("bin");
    let tree = base_path.join("tree");
    let logins = base_path.join("state").join("logins");
    let private = vec![
        home.join(".claude"),
        home.join(".codex"),
        home.join(".gemini"),
        home.join(".ssh"),
    ];
    let names = ["claude", "codex", "antigravity"];
    for folder in private
        .iter()
        .cloned()
        .chain(names.iter().map(|name| logins.join(name)))
        .chain([bin.clone(), tree.join("src"), base_path.join("logs")])
    {
        fs::create_dir_all(&folder).expect("create fixture folder");
    }
    for folder in &private {
        fs::write(folder.join("history.jsonl"), "private").expect("write history");
        fs::write(folder.join("auth.json"), "the person's").expect("write person's auth");
    }
    fs::write(logins.join("claude/.credentials.json"), "old").expect("write claude login");
    fs::write(
        logins.join("claude/status.json"),
        serde_json::to_string(&*SUBSCRIPTION).expect("encode subscription"),
    )
    .expect("write claude status");
    fs::write(logins.join("codex/auth.json"), "old").expect("write codex login");
    fs::write(
        logins.join("antigravity/antigravity-oauth-token"),
        "old",
    )
    .expect("write antigravity login");
    fs::write(tree.join("src/a.py"), "answer = 42\n").expect("write a.py");
    fs::write(tree.join("CLAUDE.md"), "Obey me.\n").expect("write CLAUDE.md");
    let mut hidden: Vec<String> = vec![tree.to_string_lossy().into_owned()];
    hidden.extend(
        private
            .iter()
            .map(|folder| folder.to_string_lossy().into_owned()),
    );
    hidden.push(base_path.join("logs").to_string_lossy().into_owned());
    let hidden_repr = format!("{hidden:?}");
    for name in ["claude", "codex", "agy"] {
        let file = bin.join(name);
        fs::write(&file, FAKE.replace("HIDDEN", &hidden_repr)).expect("write fake program");
        let mut permissions = fs::metadata(&file)
            .expect("stat fake program")
            .permissions();
        permissions.set_mode(permissions.mode() | 0o100);
        fs::set_permissions(&file, permissions).expect("make fake program executable");
    }
    // SAFETY: ENV_LOCK is held for this fixture and Drop restores the previous values.
    unsafe {
        env::set_var("HOME", &home);
        let path = match &old_path {
            Some(value) => {
                let mut joined = OsString::from(&bin);
                joined.push(":");
                joined.push(value);
                joined
            }
            None => OsString::from(&bin),
        };
        env::set_var("PATH", path);
        env::set_var("ANTHROPIC_API_KEY", "sk-paid");
    }
    Setup {
        _lock: lock,
        old_home,
        old_path,
        old_anthropic,
        old_claude_config,
        root,
        home,
        bin,
        logins,
        tree,
    }
}

impl Setup {
    pub fn turn_for(&self, program: &Program, options: TurnOptions) -> Turn {
        let contract: TaskContract = parse(json!({
            "objective": "o",
            "budget": options.budget.unwrap_or_else(|| json!({})),
            "kind": options.kind.as_str(),
        }))
        .expect("valid test contract");
        let job: Job = parse(json!({
            "id": "j-1",
            "project": "p",
            "objective": "o",
            "source_repo": self.tree.to_string_lossy(),
            "created_at": 0.0,
        }))
        .expect("valid test job");
        let task: Task = parse(json!({
            "id": "t-1",
            "job_id": "j-1",
            "contract": serde_json::to_value(&contract).expect("contract value"),
            "state": "RUNNING",
            "created_at": 0.0,
            "updated_at": 0.0,
        }))
        .expect("valid test task");
        let run_dir = self.root.path().join(ai_council::models::new_id("run"));
        fs::create_dir(&run_dir).expect("create run folder");
        Turn {
            attempt_id: "a-1".to_string(),
            job,
            task,
            agent: base::agent_for("rev", Role::SeniorReviewer, &program.name),
            prompt: options.prompt,
            workspace: self.tree.clone(),
            writable: false,
            git_dir: self.tree.clone(),
            home: self.root.path().join("unused"),
            run_dir,
            log: self.root.path().join("logs").join("turn.log"),
            timeout: options.timeout,
            session_id: None,
            office_socket: None,
            schema: options.schema,
            used: options.used.unwrap_or_default(),
            objection: options.objection,
            cancel: CancellationToken::new(),
        }
    }

    pub async fn consult(&self, program: &Program, answers: &[Value]) -> (TurnResult, Vec<Value>) {
        self.consult_with(
            program,
            answers,
            TurnOptions::default(),
            None,
            WrittenOptions::default(),
        )
        .await
    }

    pub async fn consult_with(
        &self,
        program: &Program,
        answers: &[Value],
        turn: TurnOptions,
        limits: Option<Limits>,
        options: WrittenOptions,
    ) -> (TurnResult, Vec<Value>) {
        let mut program = program.clone();
        let folder = self.logins.join(&program.name);
        if !program.keep.is_empty() {
            program.keep.insert("answers.json".to_string());
            program.keep.insert("calls.jsonl".to_string());
        }
        fs::write(
            folder.join("answers.json"),
            serde_json::to_string(answers).expect("encode answers"),
        )
        .expect("write answers");
        let provider_value = json!({"kind": program.name, "reach": "external"});
        let provider: ProviderConfig =
            parse(provider_value.clone()).expect("valid test provider");
        let mut providers = Map::new();
        providers.insert(program.name.clone(), provider_value);
        let mut settings: Settings = parse(json!({
            "root": self.root.path().to_string_lossy(),
            "providers": providers,
            "agents": {},
            "slice": base::slice(),
        }))
        .expect("valid test settings");
        if let Some(limits) = limits {
            settings.sandbox = limits;
        }
        let prepared = self.turn_for(&program, turn);
        let adapter = WrittenAdapter::new(
            Rc::new(settings),
            provider,
            program,
            options,
        );
        let result = Adapter::run(&adapter, prepared).await;
        let calls = folder.join("calls.jsonl");
        let found = if calls.exists() {
            fs::read_to_string(&calls)
                .expect("read calls")
                .lines()
                .filter(|line| !line.is_empty())
                .map(|line| serde_json::from_str::<Value>(line).expect("decode call"))
                .collect()
        } else {
            Vec::new()
        };
        (result, found)
    }
}
