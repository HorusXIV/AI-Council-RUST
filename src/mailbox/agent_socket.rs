//! Python module: `mailbox/agent_socket.py`.
//!
//! Gives one running attempt access to the office. Who is asking follows from the socket, never from the request.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::str::FromStr;
use std::time::Duration;

use serde_json::{json, Map, Value as JsonValue};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::compat;
use crate::db::DbError;
use crate::mailbox::mailbox::{Decisions, Mailbox, MailboxError, MessageRefused, SendOptions};
use crate::models::{
    Budget, DataPolicy, Decision, Evidence, Level, Message, MessageType, Role, Task, TaskContract, TaskKind,
    ValidationCommand,
};
use crate::orchestrator::store::{DelegationRefused, StoreError, TaskStore};
use crate::security::policy::{judge, Reach};

pub const MAX_REQUEST: usize = 100_000;
pub const MAX_CALLS: usize = 300;
const REQUEST_TIMEOUT_SECONDS: u64 = 30;
pub const DELEGABLE: &[Role] = &[
    Role::JuniorDeveloper,
    Role::JuniorTester,
    Role::JuniorDebugger,
    Role::JuniorExplorer,
    Role::Documentation,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub agent_id: String,
    pub task_id: String,
    pub job_id: String,
    pub attempt_id: String,
    pub kind: TaskKind,
    pub calls: usize,
}

impl Identity {
    pub fn new(
        agent_id: impl Into<String>,
        task_id: impl Into<String>,
        job_id: impl Into<String>,
        attempt_id: impl Into<String>,
        kind: TaskKind,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            task_id: task_id.into(),
            job_id: job_id.into(),
            attempt_id: attempt_id.into(),
            kind,
            calls: 0,
        }
    }
}

pub fn show(m: &Message) -> String {
    let refs = if m.refs.is_empty() {
        String::new()
    } else {
        format!(" refs: {}", m.refs.join(", "))
    };
    format!(
        "[{}] {} from {} to {} ({}{})\n{}",
        m.id, m.r#type, m.sender, m.recipient, m.evidence, refs, m.body
    )
}

#[derive(Debug)]
enum OfficeError {
    Refused(String),
    Validation(String),
    Invalid(String),
}

impl OfficeError {
    fn text(&self) -> String {
        match self {
            OfficeError::Refused(message) => format!("Refused: {message}"),
            OfficeError::Validation(message) => format!("Invalid: {message}"),
            OfficeError::Invalid(message) => format!("Invalid request: {message}"),
        }
    }
}

impl From<MailboxError> for OfficeError {
    fn from(error: MailboxError) -> Self {
        match error {
            MailboxError::MessageRefused(error) => {
                let MessageRefused(message) = error;
                OfficeError::Refused(message)
            }
            MailboxError::CircularWait(error) => OfficeError::Refused(error.0),
            MailboxError::Invalid(message) => OfficeError::Invalid(message),
            MailboxError::Db(error) => OfficeError::Invalid(error.to_string()),
            MailboxError::Store(error) => OfficeError::from(error),
        }
    }
}

impl From<StoreError> for OfficeError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::DelegationRefused(DelegationRefused(message)) => {
                OfficeError::Refused(message)
            }
            StoreError::NotFound(message) => OfficeError::Invalid(compat::repr_str(&message)),
            StoreError::Invalid(message) => OfficeError::Invalid(message),
            StoreError::IllegalTransition(error) => OfficeError::Invalid(error.0),
            StoreError::Db(error) => OfficeError::from(DbError::from(error)),
        }
    }
}

impl From<DbError> for OfficeError {
    fn from(error: DbError) -> Self {
        OfficeError::Invalid(error.to_string())
    }
}

enum Dispatch {
    Done(String),
    Unknown(String),
}

fn json_type_name(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "NoneType",
        JsonValue::Bool(_) => "bool",
        JsonValue::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        JsonValue::String(_) => "str",
        JsonValue::Array(_) => "list",
        JsonValue::Object(_) => "dict",
    }
}

fn is_truthy(value: &JsonValue) -> bool {
    match value {
        JsonValue::Null => false,
        JsonValue::Bool(value) => *value,
        JsonValue::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        JsonValue::String(value) => !value.is_empty(),
        JsonValue::Array(value) => !value.is_empty(),
        JsonValue::Object(value) => !value.is_empty(),
    }
}

fn missing_field(key: &str) -> OfficeError {
    OfficeError::Invalid(format!(
        "missing required keyword-only argument: {}",
        compat::repr_str(key)
    ))
}

fn require_string(map: &mut Map<String, JsonValue>, key: &str) -> Result<String, OfficeError> {
    match map.remove(key) {
        Some(JsonValue::String(value)) => Ok(value),
        Some(other) => Err(OfficeError::Invalid(format!(
            "{key} must be a string, not {}",
            json_type_name(&other)
        ))),
        None => Err(missing_field(key)),
    }
}

fn optional_string(
    map: &mut Map<String, JsonValue>,
    key: &str,
) -> Result<Option<String>, OfficeError> {
    match map.remove(key) {
        Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(value)) => Ok(Some(value)),
        Some(other) => Err(OfficeError::Invalid(format!(
            "{key} must be a string or null, not {}",
            json_type_name(&other)
        ))),
        None => Err(missing_field(key)),
    }
}

fn require_bool(map: &mut Map<String, JsonValue>, key: &str) -> Result<bool, OfficeError> {
    match map.remove(key) {
        Some(JsonValue::Bool(value)) => Ok(value),
        Some(other) => Err(OfficeError::Invalid(format!(
            "{key} must be a bool, not {}",
            json_type_name(&other)
        ))),
        None => Err(missing_field(key)),
    }
}

fn require_string_list(
    map: &mut Map<String, JsonValue>,
    key: &str,
) -> Result<Vec<String>, OfficeError> {
    match map.remove(key) {
        Some(JsonValue::Array(items)) => {
            let mut result = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    JsonValue::String(value) => result.push(value),
                    other => {
                        return Err(OfficeError::Invalid(format!(
                            "{key} must be a list of strings, not {}",
                            json_type_name(&other)
                        )));
                    }
                }
            }
            Ok(result)
        }
        Some(other) => Err(OfficeError::Invalid(format!(
            "{key} must be a list of strings, not {}",
            json_type_name(&other)
        ))),
        None => Err(missing_field(key)),
    }
}

fn no_extra_fields(map: &Map<String, JsonValue>) -> Result<(), OfficeError> {
    if let Some(key) = map.keys().next() {
        return Err(OfficeError::Invalid(format!(
            "got an unexpected keyword argument {}",
            compat::repr_str(key)
        )));
    }
    Ok(())
}

fn delegable_names() -> String {
    let mut names: Vec<&str> = DELEGABLE.iter().map(Role::as_str).collect();
    names.sort_unstable();
    names.join(", ")
}

struct AgentOfficeInner {
    store: TaskStore,
    mailbox: Mailbox,
    decisions: Decisions,
    reach: crate::mailbox::mailbox::ReachFn,
    wait_seconds: f64,
    wake: Rc<dyn Fn()>,
}

impl AgentOfficeInner {
    fn wake(&self) {
        (self.wake)();
    }

    fn only_main_turn(who: &Identity, what: &str) -> Result<(), OfficeError> {
        if matches!(who.kind, TaskKind::Reply | TaskKind::Review) {
            return Err(OfficeError::Refused(format!(
                "in a {} turn you cannot {what}; give your answer now",
                who.kind
            )));
        }
        Ok(())
    }

    fn answer(&self, who: &mut Identity, line: &[u8]) -> JsonValue {
        who.calls += 1;
        if who.calls > MAX_CALLS {
            return json!({
                "ok": false,
                "text": "Too many office requests in this turn. Finish your work.",
            });
        }
        match self.dispatch(who, line) {
            Ok(Dispatch::Done(text)) => {
                self.wake();
                json!({"ok": true, "text": text})
            }
            Ok(Dispatch::Unknown(name)) => json!({
                "ok": false,
                "text": format!("unknown command {name}"),
            }),
            Err(error) => json!({"ok": false, "text": error.text()}),
        }
    }

    fn dispatch(&self, who: &mut Identity, line: &[u8]) -> Result<Dispatch, OfficeError> {
        let request: JsonValue = serde_json::from_slice(line)
            .map_err(|error| OfficeError::Invalid(error.to_string()))?;
        let mut map = match request {
            JsonValue::Object(map) => map,
            other => {
                return Err(OfficeError::Invalid(format!(
                    "'{}' object has no attribute 'pop'",
                    json_type_name(&other)
                )));
            }
        };
        let command = map.remove("command").ok_or_else(|| {
            OfficeError::Invalid(compat::repr_str("command"))
        })?;
        let action = map.remove("action");
        let mut parts: Vec<String> = Vec::new();
        for (index, value) in [Some(command), action].into_iter().flatten().enumerate() {
            if !is_truthy(&value) {
                continue;
            }
            match value {
                JsonValue::String(text) => parts.push(text),
                other => {
                    return Err(OfficeError::Invalid(format!(
                        "sequence item {index}: expected str instance, {} found",
                        json_type_name(&other)
                    )));
                }
            }
        }
        let name = parts.join("_").replace('-', "_");
        let result = match name.as_str() {
            "msg_send" => self.do_msg_send(who, &mut map)?,
            "msg_read" => self.do_msg_read(who, &mut map)?,
            "msg_ack" => self.do_msg_ack(who, &mut map)?,
            "msg_thread" => self.do_msg_thread(who, &mut map)?,
            "ask_review" => self.do_ask_review(who, &mut map)?,
            "decisions" => self.do_decisions(who, &mut map)?,
            "task_submit" => self.do_task_submit(who, &mut map)?,
            _ => return Ok(Dispatch::Unknown(name)),
        };
        Ok(Dispatch::Done(result))
    }

    fn do_msg_send(
        &self,
        who: &mut Identity,
        map: &mut Map<String, JsonValue>,
    ) -> Result<String, OfficeError> {
        let to = require_string(map, "to")?;
        let type_text = require_string(map, "type")?;
        let body = require_string(map, "body")?;
        let reply_to = optional_string(map, "reply_to")?;
        let refs = require_string_list(map, "ref")?;
        let observed = require_bool(map, "observed")?;
        let urgent = require_bool(map, "urgent")?;
        let wait = require_bool(map, "wait")?;
        no_extra_fields(map)?;

        if reply_to.is_none() || wait {
            Self::only_main_turn(who, "start a new conversation or wait")?;
        }
        let reply_truthy = reply_to.as_deref().is_some_and(|value| !value.is_empty());
        let message_type = if reply_truthy && type_text == "question" {
            MessageType::Answer
        } else {
            MessageType::from_str(&type_text).map_err(OfficeError::Invalid)?
        };
        let message = self.store.db.tx(|| -> Result<Message, OfficeError> {
            let message = self.mailbox.send(SendOptions {
                task_id: who.task_id.clone(),
                sender: who.agent_id.clone(),
                recipient: to,
                r#type: message_type,
                body,
                evidence: if observed {
                    Evidence::Observed
                } else {
                    Evidence::Inferred
                },
                refs,
                urgent: urgent || wait,
                reply_to: reply_to.clone(),
                data_policy: DataPolicy::Unset,
                dedupe_key: None,
            })?;
            if wait {
                self.mailbox.wait_for_answer(
                    &who.task_id,
                    &who.agent_id,
                    &message.id,
                    self.wait_seconds,
                )?;
            }
            Ok(message)
        })?;
        if wait {
            Ok(format!(
                "Sent {} to {}. End your turn now; you continue when the answer is here.",
                message.id, message.recipient
            ))
        } else {
            Ok(format!(
                "Sent {} to {}. Go on working; the answer will be in your messages.",
                message.id, message.recipient
            ))
        }
    }

    fn do_msg_read(
        &self,
        who: &mut Identity,
        map: &mut Map<String, JsonValue>,
    ) -> Result<String, OfficeError> {
        let all = require_bool(map, "all")?;
        no_extra_fields(map)?;
        let found: Vec<Message> = self
            .mailbox
            .inbox(&who.agent_id, None, !all, false)?
            .into_iter()
            .filter(|message| message.job_id == who.job_id)
            .collect();
        let task_ids: HashSet<String> =
            found.iter().map(|message| message.task_id.clone()).collect();
        for task_id in task_ids {
            let _ = self.mailbox.inbox(
                &who.agent_id,
                Some(&task_id),
                true,
                true,
            )?;
        }
        if found.is_empty() {
            Ok("No messages.".to_string())
        } else {
            Ok(found
                .iter()
                .map(show)
                .collect::<Vec<_>>()
                .join("\n\n"))
        }
    }

    fn do_msg_ack(
        &self,
        who: &mut Identity,
        map: &mut Map<String, JsonValue>,
    ) -> Result<String, OfficeError> {
        let id = require_string(map, "id")?;
        no_extra_fields(map)?;
        self.mailbox.ack(&who.agent_id, &id)?;
        Ok("Confirmed.".to_string())
    }

    fn do_msg_thread(
        &self,
        who: &mut Identity,
        map: &mut Map<String, JsonValue>,
    ) -> Result<String, OfficeError> {
        no_extra_fields(map)?;
        let reach = (self.reach)(&who.agent_id);
        let job = self.store.job(&who.job_id)?;
        let visible: Vec<Message> = self
            .mailbox
            .thread(&who.task_id, 50)?
            .into_iter()
            .filter(|message| judge(reach, message.data_policy, &job).allowed)
            .collect();
        if visible.is_empty() {
            Ok("No messages.".to_string())
        } else {
            Ok(visible
                .iter()
                .map(show)
                .collect::<Vec<_>>()
                .join("\n\n"))
        }
    }

    fn do_ask_review(
        &self,
        who: &mut Identity,
        map: &mut Map<String, JsonValue>,
    ) -> Result<String, OfficeError> {
        let body = require_string(map, "body")?;
        no_extra_fields(map)?;
        Self::only_main_turn(who, "ask for a review")?;
        let message = self.mailbox.send(SendOptions {
            task_id: who.task_id.clone(),
            sender: who.agent_id.clone(),
            recipient: format!("role:{}", Role::JuniorReviewer),
            r#type: MessageType::ReviewRequest,
            body,
            ..SendOptions::default()
        })?;
        Ok(format!(
            "Asked {} ({}).",
            message.recipient, message.id
        ))
    }

    fn do_decisions(
        &self,
        who: &mut Identity,
        map: &mut Map<String, JsonValue>,
    ) -> Result<String, OfficeError> {
        let add = optional_string(map, "add")?;
        let body = require_string(map, "body")?;
        no_extra_fields(map)?;
        if let Some(title) = add.filter(|value| !value.is_empty()) {
            Self::only_main_turn(who, "record decisions")?;
            if body.trim().is_empty()
                || title.chars().count() > 200
                || body.chars().count() > 4000
            {
                return Err(OfficeError::Invalid(
                    "a decision needs a short title and a reason of at most 4000 characters"
                        .to_string(),
                ));
            }
            let decision: Decision = self.decisions.record(
                &who.job_id,
                &who.agent_id,
                &title,
                &body,
                Some(&who.task_id),
                DataPolicy::Unset,
                None,
            )?;
            return Ok(format!("Recorded {}.", decision.id));
        }
        let found = self.decisions.list(
            &who.job_id,
            (self.reach)(&who.agent_id),
            true,
        )?;
        if found.is_empty() {
            Ok("No decisions yet.".to_string())
        } else {
            Ok(found
                .iter()
                .map(|decision| {
                    format!(
                        "[{}] {} ({}): {}",
                        decision.id, decision.title, decision.author, decision.body
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
    }

    fn do_task_submit(
        &self,
        who: &mut Identity,
        map: &mut Map<String, JsonValue>,
    ) -> Result<String, OfficeError> {
        let role_text = require_string(map, "role")?;
        let path = require_string_list(map, "path")?;
        let check = require_string_list(map, "check")?;
        let spec = require_string(map, "spec")?;
        let wait = require_bool(map, "wait")?;
        let objective = require_string(map, "objective")?;
        no_extra_fields(map)?;

        Self::only_main_turn(who, "delegate work")?;
        let role = Role::from_str(&role_text).map_err(OfficeError::Invalid)?;
        if !DELEGABLE.contains(&role) {
            return Err(OfficeError::Refused(format!(
                "possible roles: {}. Ask others with `msg send`",
                delegable_names()
            )));
        }
        let reading = role == Role::JuniorExplorer;
        let permitted_paths = if path.is_empty() {
            self.store.get(&who.task_id)?.contract.permitted_paths
        } else {
            path
        };
        let contract = TaskContract {
            objective,
            specification: spec,
            kind: if reading {
                TaskKind::Research
            } else {
                TaskKind::Implement
            },
            change: None,
            role,
            agent: None,
            permitted_paths,
            acceptance_paths: Vec::new(),
            validation: check
                .into_iter()
                .map(|run| ValidationCommand {
                    run,
                    timeout: 600,
                    must_match: None,
                })
                .collect(),
            acceptance_criteria: Vec::new(),
            required_artifacts: Vec::new(),
            complexity: Level::Low,
            risk: Level::Low,
            data_policy: DataPolicy::Unset,
            deadline: None,
            budget: Budget::default(),
        };
        let contract_value = serde_json::to_value(&contract)
            .map_err(|error| OfficeError::Invalid(error.to_string()))?;
        let contract: TaskContract =
            crate::models::parse(contract_value.clone())
                .map_err(|invalid| OfficeError::Validation(invalid.reason))?;
        let payload = json!([&who.task_id, contract_value]);
        let encoded = compat::json_dumps(&payload);
        let digest = Sha256::digest(encoded.as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let key = format!("delegate:{hex}");
        let child: Task = self.store.db.tx(|| -> Result<Task, OfficeError> {
            let child = self.store.delegate(
                &who.task_id,
                &contract,
                &key,
                &who.agent_id,
                None,
            )?;
            if wait {
                self.mailbox.wait_for_task(
                    &who.task_id,
                    &who.agent_id,
                    &child.id,
                    self.wait_seconds * 4.0,
                )?;
            }
            Ok(child)
        })?;
        let end = if wait {
            " End your turn now; you continue when it is done."
        } else {
            " Do not change those files yourself."
        };
        Ok(format!("Submitted {}.{end}", child.id))
    }
}

struct Server {
    cancel: CancellationToken,
    accept: JoinHandle<()>,
    path: PathBuf,
}

pub struct AgentOffice {
    inner: Rc<AgentOfficeInner>,
    servers: HashMap<String, Server>,
}

impl AgentOffice {
    pub fn new<F>(
        store: TaskStore,
        mailbox: Mailbox,
        decisions: Decisions,
        reach: F,
        wait_seconds: f64,
    ) -> Self
    where
        F: Fn(&str) -> Reach + 'static,
    {
        Self {
            inner: Rc::new(AgentOfficeInner {
                store,
                mailbox,
                decisions,
                reach: Rc::new(reach),
                wait_seconds,
                wake: Rc::new(|| ()),
            }),
            servers: HashMap::new(),
        }
    }

    pub fn with_wake<W>(mut self, wake: W) -> Self
    where
        W: Fn() + 'static,
    {
        Rc::get_mut(&mut self.inner)
            .expect("the office is not shared yet")
            .wake = Rc::new(wake);
        self
    }

    pub async fn open(&mut self, who: Identity, path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let attempt_id = who.attempt_id.clone();
        let inner = Rc::clone(&self.inner);
        let shared = Rc::new(RefCell::new(who));
        let for_task = Rc::clone(&shared);
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let handle = tokio::task::spawn_local(async move {
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((mut stream, _)) => {
                                let inner = Rc::clone(&inner);
                                let shared = Rc::clone(&for_task);
                                let token = token.clone();
                                tokio::task::spawn_local(async move {
                                    tokio::select! {
                                        _ = token.cancelled() => {}
                                        _ = handle_connection(inner, shared, &mut stream) => {}
                                    }
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });
        self.servers.insert(
            attempt_id,
            Server {
                cancel,
                accept: handle,
                path: path.to_path_buf(),
            },
        );
        Ok(())
    }

    pub async fn close(&mut self, attempt_id: &str) {
        if let Some(server) = self.servers.remove(attempt_id) {
            server.cancel.cancel();
            server.accept.abort();
            match fs::remove_file(&server.path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => {}
            }
        }
    }

    pub fn answer(&self, who: &mut Identity, line: &[u8]) -> JsonValue {
        self.inner.answer(who, line)
    }
}

impl Drop for AgentOffice {
    fn drop(&mut self) {
        for (_, server) in self.servers.drain() {
            server.cancel.cancel();
            server.accept.abort();
            let _ = fs::remove_file(server.path);
        }
    }
}

async fn read_line(stream: &mut UnixStream, limit: usize) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return Some(buffer);
        }
        let part = &chunk[..read];
        if let Some(index) = part.iter().position(|byte| *byte == b'\n') {
            let length = buffer.len() + index + 1;
            if length > limit {
                return None;
            }
            buffer.extend_from_slice(&part[..=index]);
            return Some(buffer);
        }
        buffer.extend_from_slice(part);
        if buffer.len() > limit {
            return None;
        }
    }
}

async fn handle_connection(
    inner: Rc<AgentOfficeInner>,
    who: Rc<RefCell<Identity>>,
    stream: &mut UnixStream,
) {
    let work = async {
        let Some(line) = read_line(stream, MAX_REQUEST).await else {
            return;
        };
        let reply = {
            let mut who = who.borrow_mut();
            inner.answer(&mut who, &line)
        };
        let text = compat::json_dumps(&reply);
        if stream.write_all(text.as_bytes()).await.is_err() {
            return;
        }
        let _ = stream.flush().await;
    };
    let _ = tokio::time::timeout(
        Duration::from_secs(REQUEST_TIMEOUT_SECONDS),
        work,
    )
    .await;
}
