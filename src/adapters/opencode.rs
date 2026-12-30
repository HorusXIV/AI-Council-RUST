//! Python module: `adapters/opencode.py`.
//!
//! Junior agents: OpenCode inside the sandbox, talking to Planet Express through the broker.

use std::cell::RefCell;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use async_trait::async_trait;
use serde_json::Value;

use crate::adapters::base::{Adapter, Turn};
use crate::compat;
use crate::config::{OrderedMap, ProviderConfig, Settings};
use crate::models::{Gauge, Outcome, TurnResult};
use crate::security::broker::{Broker, Grant, MAX_UPSTREAM_FAILURES};
use crate::security::policy::Reach;
use crate::security::sandbox::{self, Completed, FILES, Sandbox};
use crate::security::supplies::{Supplies, SuppliesError};
use crate::skills::discover as discover_skills;

pub use crate::skills::{INSIDE as SKILLS_INSIDE, PORT, opencode_config};

pub const BROKER: &str = "/run/council/broker.sock";
pub const OFFICE: &str = "/run/council/office.sock";
pub const DENIED: &[&str] = &[
    "webfetch",
    "websearch",
    "codesearch",
    "task",
    "subagent",
    "question",
    "skill",
    "external_directory",
];

// Small private copies of constants of modules that are not ported yet.
const DOCUMENTS_INSIDE: &str = "/documents";
const REFERENCES_INSIDE: &str = "/references";

fn documents_place(settings: &Settings, job_id: &str) -> PathBuf {
    settings.documents(job_id)
}

fn references_place(worktrees: &Path, job_id: &str) -> PathBuf {
    worktrees.join(job_id).join("references")
}

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

fn expanduser(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if text == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = text.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    } else if let Some(rest) = text.strip_prefix('~') {
        let (name, tail) = match rest.split_once('/') {
            Some((name, tail)) => (name, Some(tail)),
            None => (rest, None),
        };
        if !name.is_empty() {
            if let Ok(Some(user)) = nix::unistd::User::from_name(name) {
                return match tail {
                    Some(tail) => user.dir.join(tail),
                    None => user.dir,
                };
            }
        }
    }
    path.to_path_buf()
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn which_in(program: &str, paths: &[String]) -> Option<PathBuf> {
    for folder in paths {
        let candidate = if folder.is_empty() {
            PathBuf::from(".").join(program)
        } else {
            PathBuf::from(folder).join(program)
        };
        if executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn which(program: &str) -> Option<PathBuf> {
    let value = env::var_os("PATH")?;
    let paths: Vec<String> = env::split_paths(&value)
        .map(|folder| folder.to_string_lossy().into_owned())
        .collect();
    which_in(program, &paths)
}

pub fn find_opencode() -> Option<PathBuf> {
    let found = which("opencode").or_else(|| {
        let home = home_dir()?;
        Some(home.join(".opencode").join("bin").join("opencode"))
    })?;
    let path = fs::canonicalize(&found).ok()?;
    path.is_file().then_some(path)
}

pub struct OpenCodeAdapter {
    settings: Rc<Settings>,
    provider: ProviderConfig,
    make_broker: Rc<dyn Fn() -> Rc<Broker>>,
    supplies: Rc<Supplies>,
    broker: RefCell<Option<Rc<Broker>>>,
}

type MakeBroker = Rc<dyn Fn() -> Rc<Broker>>;

impl OpenCodeAdapter {
    pub fn new(
        settings: Rc<Settings>,
        provider: ProviderConfig,
        make_broker: MakeBroker,
        supplies: Rc<Supplies>,
    ) -> Self {
        OpenCodeAdapter {
            settings,
            provider,
            make_broker,
            supplies,
            broker: RefCell::new(None),
        }
    }

    /// Created on first use, so that the key file is only read when a turn really needs it.
    pub fn broker(&self) -> Rc<Broker> {
        if let Some(broker) = self.broker.borrow().as_ref() {
            return broker.clone();
        }
        let created = (self.make_broker)();
        *self.broker.borrow_mut() = Some(created.clone());
        created
    }
}

#[async_trait(?Send)]
impl Adapter for OpenCodeAdapter {
    fn written(&self) -> bool {
        false
    }

    async fn problems(&self) -> Vec<String> {
        let mut found: Vec<String> = sandbox::missing_tools()
            .into_iter()
            .map(|tool| format!("{tool} is not installed"))
            .collect();
        if find_opencode().is_none() {
            found.push("OpenCode is not installed".to_string());
        }
        if let Some(key) = &self.provider.api_key_file {
            if !key.is_empty() && !expanduser(Path::new(key)).is_file() {
                found.push(format!("no API key at {key}"));
            }
        }
        found
    }

    fn capacity(&self) -> usize {
        if let Some(turns) = self.provider.max_turns {
            return turns as usize;
        }
        let limit = match self.broker.borrow().as_ref() {
            Some(broker) => broker.limiter.limit(),
            None => self.settings.concurrency.requests,
        };
        (limit + std::cmp::max(1, limit / 2)) as usize
    }

    fn gauge(&self) -> Option<Gauge> {
        self.broker
            .borrow()
            .as_ref()
            .map(|broker| broker.limiter.gauge())
    }

    async fn aclose(&self) {
        let broker = self.broker.borrow().as_ref().cloned();
        if let Some(broker) = broker {
            broker.aclose().await;
        }
    }

    async fn run(&self, turn: Turn) -> TurnResult {
        let Some(binary) = find_opencode() else {
            return TurnResult {
                outcome: Outcome::Unavailable,
                text: String::new(),
                structured: None,
                session_id: None,
                usage: Default::default(),
                detail: "OpenCode is not installed".to_string(),
                retry_at: None,
            };
        };
        let budget = &turn.task.contract.budget;
        let (max_requests, max_tokens) = budget.allowed(self.provider.reach == Reach::External);
        let mut models = HashSet::new();
        models.insert(turn.agent.model.clone());
        let grant = Rc::new(RefCell::new(Grant::new(
            turn.task.id.clone(),
            turn.attempt_id.clone(),
            max_requests - turn.used.requests as f64,
            max_tokens - turn.used.total() as f64,
            models,
        )));
        let skills = discover_skills(self.settings.skills()).expect("discover skills");
        let mut seen = HashSet::new();
        let mut skill_names = Vec::new();
        for skill in &skills {
            for name in [skill.id.clone(), skill.name.clone()] {
                if seen.insert(name.clone()) {
                    skill_names.push(name);
                }
            }
        }
        let session = match &turn.session_id {
            Some(session) if !session.is_empty() => session.clone(),
            _ => {
                let id = uuid::Uuid::new_v4().simple().to_string();
                format!("ses_{}", &id[..24])
            }
        };
        let config = turn.run_dir.join("opencode");
        fs::create_dir_all(&config).expect("create OpenCode config folder");
        if !skills.is_empty() {
            fs::create_dir_all(config.join("skills")).expect("create OpenCode skills folder");
        }
        let mut near: Vec<(String, PathBuf)> = Vec::new();
        for (inside, folder) in [
            (
                DOCUMENTS_INSIDE,
                documents_place(&self.settings, &turn.job.id),
            ),
            (
                REFERENCES_INSIDE,
                references_place(&self.settings.worktrees(), &turn.job.id),
            ),
        ] {
            if folder.is_dir() {
                near.push((inside.to_string(), folder));
            }
        }
        let readable: Vec<&str> = near.iter().map(|(inside, _)| inside.as_str()).collect();
        let rules = opencode_config(&turn.agent.model, turn.writable, &skill_names, &readable);
        fs::write(config.join("opencode.json"), compat::json_dumps(&rules))
            .expect("write OpenCode configuration");
        let broker_socket = turn.run_dir.join("broker.sock");

        let mut readonly: OrderedMap<PathBuf> = OrderedMap::new();
        readonly.insert("/opt/opencode".to_string(), binary);
        readonly.insert("/etc/opencode".to_string(), config.clone());
        readonly.insert(
            "/opt/council/bin/ai-council".to_string(),
            FILES.join("ai-council"),
        );
        if !skills.is_empty() {
            readonly.insert(SKILLS_INSIDE.to_string(), self.settings.skills());
        }
        for (inside, folder) in &near {
            readonly.insert(inside.clone(), folder.clone());
        }
        let mut sockets: OrderedMap<PathBuf> = OrderedMap::new();
        sockets.insert(BROKER.to_string(), broker_socket.clone());
        if let Some(office) = &turn.office_socket {
            sockets.insert(OFFICE.to_string(), office.clone());
        }
        let box_ = Sandbox {
            workspace: turn.workspace.clone(),
            writable: turn.writable,
            home: Some(turn.home.clone()),
            git_dir: Some(turn.git_dir.clone()),
            readonly,
            sockets,
            tools: turn.job.tools.clone(),
            env: OrderedMap::new(),
            masked: vec![
                ".opencode".to_string(),
                ".claude".to_string(),
                ".agents".to_string(),
                "opencode.json".to_string(),
                "opencode.jsonc".to_string(),
            ],
            proxy: Some((PORT, BROKER.to_string())),
            packages: None,
            layers: OrderedMap::new(),
            limits: self.settings.sandbox.clone(),
        };
        let command = vec![
            "/opt/opencode".to_string(),
            "run".to_string(),
            "--standalone".to_string(),
            "--session".to_string(),
            session.clone(),
            "--agent".to_string(),
            "council".to_string(),
            "--format".to_string(),
            "json".to_string(),
            "--".to_string(),
            turn.prompt.clone(),
        ];
        let broker = self.broker();
        broker
            .open(grant.clone(), &broker_socket)
            .await
            .expect("open broker socket");
        let outcome = self
            .supplies
            .run(
                box_,
                &command,
                turn.timeout,
                Some(&turn.log),
                turn.cancel.clone(),
            )
            .await;
        broker.close(&turn.attempt_id).await;
        if turn.cancel.is_cancelled() {
            return TurnResult {
                outcome: Outcome::Cancelled,
                text: String::new(),
                structured: None,
                session_id: None,
                usage: Default::default(),
                detail: String::new(),
                retry_at: None,
            };
        }
        match outcome {
            Err(SuppliesError::Sandbox(error)) => TurnResult {
                outcome: Outcome::Unavailable,
                text: String::new(),
                structured: None,
                session_id: None,
                usage: grant.borrow().usage.clone(),
                detail: error.to_string(),
                retry_at: None,
            },
            Err(other) => panic!("{other}"),
            Ok(done) => classify(&done, &grant.borrow(), &session),
        }
    }
}

pub fn classify(done: &Completed, grant: &Grant, session: &str) -> TurnResult {
    let (text, error) = parse_events(&done.output);
    let mut result = TurnResult {
        outcome: Outcome::Ok,
        text,
        structured: None,
        session_id: Some(session.to_string()),
        usage: grant.usage.clone(),
        detail: error.clone(),
        retry_at: None,
    };
    if grant.exhausted {
        result.outcome = Outcome::Budget;
        result.detail = "the inference budget of the task is used up".to_string();
    } else if grant.failures != 0
        && (done.exit_code != 0 || !error.is_empty() || grant.failures >= MAX_UPSTREAM_FAILURES)
    {
        let rejected = grant.last_failure.contains("API key");
        result.outcome = if rejected {
            Outcome::Auth
        } else {
            Outcome::Unavailable
        };
        result.detail = grant.last_failure.clone();
        result.retry_at = grant.retry_at;
    } else if done.timed_out {
        result.outcome = Outcome::Timeout;
        result.detail = format!("stopped after {}s", compat::round_half_even(done.seconds));
    } else if done.exit_code != 0 || !error.is_empty() {
        result.outcome = Outcome::Error;
        result.detail = if !error.is_empty() {
            error
        } else {
            let tail: String = done
                .output
                .chars()
                .rev()
                .take(500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("OpenCode ended with exit code {}: {tail}", done.exit_code)
        };
    } else if grant.usage.requests == 0 {
        result.outcome = Outcome::Error;
        result.detail = "OpenCode ended without asking the model anything".to_string();
    }
    result
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                value != 0
            } else if let Some(value) = number.as_u64() {
                value != 0
            } else {
                number.as_f64().map(|value| value != 0.0).unwrap_or(true)
            }
        }
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    }
}

fn python_repr_value(value: &Value) -> String {
    match value {
        Value::String(text) => compat::repr_str(text),
        _ => python_str_value(value),
    }
}

fn python_str_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(_) => compat::json_dumps(value),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let joined: Vec<String> = items.iter().map(python_repr_value).collect();
            format!("[{}]", joined.join(", "))
        }
        Value::Object(entries) => {
            let joined: Vec<String> = entries
                .iter()
                .map(|(key, item)| {
                    format!("{}: {}", compat::repr_str(key), python_repr_value(item))
                })
                .collect();
            format!("{{{}}}", joined.join(", "))
        }
    }
}

fn python_str(value: Option<&Value>) -> String {
    match value {
        None => "None".to_string(),
        Some(value) => python_str_value(value),
    }
}

fn python_strip(text: &str) -> &str {
    fn space(ch: char) -> bool {
        ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
    }
    text.trim_matches(space)
}

pub fn parse_events(output: &str) -> (String, String) {
    let mut texts: Vec<(String, Vec<String>)> = Vec::new();
    let mut error = String::new();
    for line in compat::splitlines(output) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(event) = value.as_object() else {
            continue;
        };
        let kind = event.get("type").and_then(Value::as_str);
        if kind == Some("text") {
            let part = match event.get("part") {
                Some(value) if truthy(value) => {
                    Some(value.as_object().expect("OpenCode text part is an object"))
                }
                _ => None,
            };
            let message_id = python_str(part.and_then(|part| part.get("messageID")));
            let text = match part.and_then(|part| part.get("text")) {
                Some(value) => python_str_value(value),
                None => String::new(),
            };
            match texts.iter_mut().find(|(key, _)| *key == message_id) {
                Some((_, parts)) => parts.push(text),
                None => texts.push((message_id, vec![text])),
            }
        } else if kind == Some("error") {
            let dumped = compat::json_dumps(event.get("error").unwrap_or(&Value::Null));
            error = dumped.chars().take(1000).collect();
        }
    }
    let last = texts
        .last()
        .map(|(_, parts)| parts.join("\n"))
        .unwrap_or_default();
    (python_strip(&last).to_string(), error)
}
