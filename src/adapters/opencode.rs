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
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::adapters::base::{Adapter, Turn};
use crate::compat;
use crate::config::{OrderedMap, ProviderConfig, Settings};
use crate::models::{Gauge, Outcome, TurnResult};
use crate::security::broker::{Broker, Grant, MAX_UPSTREAM_FAILURES};
use crate::security::packages::{Packages, Way};
use crate::security::policy::Reach;
use crate::security::sandbox::{
    self, Completed, FILES, Limits, Sandbox, SandboxUnavailable,
};
use crate::security::tools::search_path;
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
        let (max_requests, max_tokens) =
            budget.allowed(self.provider.reach == Reach::External);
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
        let rules = opencode_config(
            &turn.agent.model,
            turn.writable,
            &skill_names,
            &readable,
        );
        fs::write(
            config.join("opencode.json"),
            compat::json_dumps(&rules),
        )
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
                &box_,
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
            Err(error) => TurnResult {
                outcome: Outcome::Unavailable,
                text: String::new(),
                structured: None,
                session_id: None,
                usage: grant.borrow().usage.clone(),
                detail: error.to_string(),
                retry_at: None,
            },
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
        && (done.exit_code != 0
            || !error.is_empty()
            || grant.failures >= MAX_UPSTREAM_FAILURES)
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
        result.detail = format!(
            "stopped after {}s",
            compat::round_half_even(done.seconds)
        );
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
                Some(value) if truthy(value) => Some(
                    value
                        .as_object()
                        .expect("OpenCode text part is an object"),
                ),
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

// A small private copy of `security/supplies.py` until that module is ported: the OpenCode turn needs to run inside
// the package proxy and report the registries that did not answer.
const LIST: &str = ".cache/cabal/packages";
const LIST_AGE: f64 = 7.0 * 86400.0;
const LIST_PAUSES: [f64; 2] = [20.0, 70.0];

pub struct Supplies {
    slice: String,
    folder: PathBuf,
    packages: Rc<Packages>,
    listing: Rc<tokio::sync::Mutex<()>>,
}

impl Supplies {
    pub fn new(settings: Rc<Settings>) -> Self {
        let folder = settings.downloads();
        let packages = Rc::new(Packages::new(
            settings.packages.clone(),
            None,
            Some(folder.join("files")),
        ));
        Supplies {
            slice: settings.slice.clone(),
            folder,
            packages,
            listing: Rc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub async fn run(
        &self,
        box_: &Sandbox,
        command: &[String],
        timeout: f64,
        log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SandboxUnavailable> {
        let way = self
            .packages
            .way()
            .await
            .expect("open the package proxy");
        let run_box;
        let box_ref = if way.folder.is_some() {
            let mut changed = box_.clone();
            changed.packages = way.folder.clone();
            changed.layers = self.haskell(&way, box_, cancel.clone()).await?;
            run_box = changed;
            &run_box
        } else {
            box_
        };
        let mut done =
            sandbox::run(box_ref, command, timeout, &self.slice, log, cancel).await?;
        let mut unreachable: Vec<String> = way.unreachable().into_iter().collect();
        unreachable.sort();
        done.unreachable = unreachable;
        Ok(done)
    }

    async fn haskell(
        &self,
        way: &Way,
        box_: &Sandbox,
        cancel: CancellationToken,
    ) -> Result<OrderedMap<PathBuf>, SandboxUnavailable> {
        let mut found = OrderedMap::new();
        if path_in_tools(&box_.tools, "cabal").is_none() {
            return Ok(found);
        }
        let _guard = self.listing.lock().await;
        let mut there = haskell_listings(&self.folder);
        let old = match there.last() {
            None => true,
            Some(path) => {
                let stamp = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("haskell-"))
                    .and_then(|text| text.parse::<i64>().ok())
                    .unwrap_or(0);
                crate::models::now() - stamp as f64 > LIST_AGE
            }
        };
        if old && is_haskell(&box_.workspace) {
            let mut new = self.list(way, &box_.tools, cancel.clone()).await?;
            if there.is_empty() {
                for pause in LIST_PAUSES {
                    if new.is_some() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs_f64(pause)).await;
                    new = self.list(way, &box_.tools, cancel.clone()).await?;
                }
            }
            if let Some(path) = new {
                there.push(path);
            }
            if there.len() > 2 {
                let old: Vec<PathBuf> = there[..there.len() - 2].to_vec();
                let _ = tokio::task::spawn_blocking(move || {
                    for folder in old {
                        let _ = fs::remove_dir_all(folder);
                    }
                })
                .await;
            }
        }
        if let Some(last) = there.last() {
            found.insert(format!("/home/worker/{LIST}"), last.clone());
        }
        Ok(found)
    }

    async fn list(
        &self,
        way: &Way,
        tools: &[String],
        cancel: CancellationToken,
    ) -> Result<Option<PathBuf>, SandboxUnavailable> {
        fs::create_dir_all(&self.folder).expect("create downloads folder");
        let temp = tempfile::Builder::new()
            .prefix("new-")
            .tempdir_in(&self.folder)
            .expect("create temporary folder");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        fs::create_dir(&home).expect("create home folder");
        fs::create_dir(&work).expect("create work folder");
        let mut box_ = Sandbox::new(&work);
        box_.home = Some(home.clone());
        box_.tools = tools.to_vec();
        box_.packages = way.folder.clone();
        box_.limits = Limits {
            file_mb: 4096,
            ..Limits::default()
        };
        let command = vec!["cabal".to_string(), "update".to_string()];
        let done = sandbox::run(
            &box_,
            &command,
            600.0,
            &self.slice,
            None,
            cancel,
        )
        .await?;
        let listing = home.join(LIST);
        if done.exit_code != 0 || !listing.is_dir() {
            let tail: String = done
                .output
                .chars()
                .rev()
                .take(300)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            log::warn!("the list of Haskell packages could not be loaded: {tail}");
            return Ok(None);
        }
        let stamp = crate::models::now() as i64;
        let destination = self.folder.join(format!("haskell-{stamp}"));
        fs::rename(listing, &destination).expect("keep the list of Haskell packages");
        Ok(Some(destination))
    }
}

fn path_in_tools(tools: &[String], program: &str) -> Option<PathBuf> {
    let mut paths = search_path(tools);
    paths.push("/usr/local/bin".to_string());
    paths.push("/usr/bin".to_string());
    which_in(program, &paths)
}

fn haskell_listings(folder: &Path) -> Vec<PathBuf> {
    let pattern = folder.join("haskell-*[0-9]");
    let Some(pattern) = pattern.to_str() else {
        return Vec::new();
    };
    let Ok(entries) = glob::glob(pattern) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries.filter_map(Result::ok).collect();
    found.sort();
    found
}

fn is_haskell(workspace: &Path) -> bool {
    for pattern in ["*.cabal", "cabal.project", "*/*.cabal", "*/*/*.cabal"] {
        let full = workspace.join(pattern);
        let Some(full) = full.to_str() else {
            continue;
        };
        if let Ok(mut entries) = glob::glob(full) {
            if entries.next().is_some() {
                return true;
            }
        }
    }
    false
}
