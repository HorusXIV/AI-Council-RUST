//! Python module: `mailbox/mailbox.py`.
//!
//! Messages between agents, waiting for answers, and the decisions log.
//!
//! A message is information, never authority: nothing in this module changes a contract, a state or a permission.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::str::FromStr;

use rusqlite::types::Value;
use rusqlite::ToSql;
use serde_json::json;

use crate::compat;
use crate::config::{OrderedMap, Staff};
use crate::db::{Database, DbError, EventAt, Row};
use crate::models::{
    new_id, now, AgentDef, Budget, DataPolicy, Decision, Evidence, Message, MessageType, TaskState,
};
use crate::orchestrator::states;
use crate::orchestrator::store::{StoreError, TaskStore};
use crate::security::policy::{inherit, judge, strictest, Reach};

pub const HUMAN: &str = "human";
pub const ORCHESTRATOR: &str = "orchestrator";
pub const MAX_BODY: usize = 8000;
pub const MAX_REFS: usize = 20;
pub const MAX_REF: usize = 300;
pub const NEEDS_TURN: &[MessageType] = &[
    MessageType::Question,
    MessageType::Blocker,
    MessageType::ReviewRequest,
    MessageType::Handoff,
];

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MessageRefused(pub String);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CircularWait(pub String);

/// What can go wrong in this module: a refusal, a wait circle, or a failing store or database.
#[derive(Debug, thiserror::Error)]
pub enum MailboxError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    MessageRefused(#[from] MessageRefused),
    #[error(transparent)]
    CircularWait(#[from] CircularWait),
    #[error("{0}")]
    Invalid(String),
}

impl MailboxError {
    fn refused(message: impl Into<String>) -> Self {
        MessageRefused(message.into()).into()
    }

    fn circular(message: impl Into<String>) -> Self {
        CircularWait(message.into()).into()
    }
}

/// Where an agent id can be found, either configured or as an elastic copy.
pub trait AgentMap {
    fn get_agent(&self, agent_id: &str) -> Option<AgentDef>;
    fn all_agents(&self) -> Vec<AgentDef>;
}

impl AgentMap for OrderedMap<AgentDef> {
    fn get_agent(&self, agent_id: &str) -> Option<AgentDef> {
        self.get(agent_id).cloned()
    }

    fn all_agents(&self) -> Vec<AgentDef> {
        self.values().cloned().collect()
    }
}

impl AgentMap for Staff {
    fn get_agent(&self, agent_id: &str) -> Option<AgentDef> {
        self.get(agent_id)
    }

    fn all_agents(&self) -> Vec<AgentDef> {
        self.values().cloned().collect()
    }
}

impl<T: AgentMap + ?Sized> AgentMap for &T {
    fn get_agent(&self, agent_id: &str) -> Option<AgentDef> {
        (**self).get_agent(agent_id)
    }

    fn all_agents(&self) -> Vec<AgentDef> {
        (**self).all_agents()
    }
}

impl<T: AgentMap + ?Sized> AgentMap for Rc<T> {
    fn get_agent(&self, agent_id: &str) -> Option<AgentDef> {
        (**self).get_agent(agent_id)
    }

    fn all_agents(&self) -> Vec<AgentDef> {
        (**self).all_agents()
    }
}

pub type ReachFn = Rc<dyn Fn(&str) -> Reach>;

/// `PendingTurn` from Python: unread messages for which an agent should be given a turn, not before `due_at`.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingTurn {
    pub agent_id: String,
    pub job_id: String,
    pub messages: Vec<Message>,
    pub due_at: f64,
}

fn text(value: impl Into<String>) -> Value {
    Value::Text(value.into())
}

fn optional_text(value: Option<String>) -> Value {
    match value {
        Some(value) => Value::Text(value),
        None => Value::Null,
    }
}

fn optional_float(value: Option<f64>) -> Value {
    match value {
        Some(value) => Value::Real(value),
        None => Value::Null,
    }
}

fn insert_row(db: &Database, table: &str, values: &[(&str, Value)]) -> Result<(), DbError> {
    let columns = values
        .iter()
        .map(|(column, _)| format!("\"{column}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let marks = vec!["?"; values.len()].join(", ");
    let params: Vec<&dyn ToSql> = values
        .iter()
        .map(|(_, value)| value as &dyn ToSql)
        .collect();
    db.execute(
        &format!("INSERT INTO {table} ({columns}) VALUES ({marks})"),
        &params,
    )?;
    Ok(())
}

fn parse_value<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, MailboxError> {
    crate::models::parse(serde_json::from_str(text).map_err(|error| {
        MailboxError::Invalid(format!("invalid JSON in the database: {error}"))
    })?)
    .map_err(|error| MailboxError::Invalid(error.to_string()))
}

fn parse_enum<T: FromStr>(text: &str) -> Result<T, MailboxError>
where
    T::Err: std::fmt::Display,
{
    T::from_str(text).map_err(|error| MailboxError::Invalid(error.to_string()))
}

pub fn message(row: &Row) -> Result<Message, MailboxError> {
    let refs_text: String = row.get("refs");
    let refs: Vec<String> = parse_value(&refs_text)?;
    let type_text: String = row.get("type");
    let evidence_text: String = row.get("evidence");
    let policy_text: String = row.get("data_policy");
    Ok(Message {
        id: row.get("id"),
        job_id: row.get("job_id"),
        task_id: row.get("task_id"),
        thread_id: row.get("thread_id"),
        reply_to: row.get("reply_to"),
        sender: row.get("sender"),
        recipient: row.get("recipient"),
        r#type: parse_enum(&type_text)?,
        body: row.get("body"),
        evidence: parse_enum(&evidence_text)?,
        refs,
        urgent: row.get::<i64>("urgent") != 0,
        data_policy: parse_enum(&policy_text)?,
        created_at: row.get("created_at"),
        read_at: row.get("read_at"),
        acked_at: row.get("acked_at"),
    })
}

pub fn decision(row: &Row) -> Result<Decision, MailboxError> {
    let policy_text: String = row.get("data_policy");
    Ok(Decision {
        id: row.get("id"),
        job_id: row.get("job_id"),
        task_id: row.get("task_id"),
        author: row.get("author"),
        title: row.get("title"),
        body: row.get("body"),
        data_policy: parse_enum(&policy_text)?,
        supersedes: row.get("supersedes"),
        created_at: row.get("created_at"),
    })
}

/// The keyword arguments of `Mailbox.send`, with the same defaults.
#[derive(Clone, Debug)]
pub struct SendOptions {
    pub task_id: String,
    pub sender: String,
    pub recipient: String,
    pub r#type: MessageType,
    pub body: String,
    pub evidence: Evidence,
    pub refs: Vec<String>,
    pub urgent: bool,
    pub reply_to: Option<String>,
    pub data_policy: DataPolicy,
    pub dedupe_key: Option<String>,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            task_id: String::new(),
            sender: String::new(),
            recipient: String::new(),
            r#type: MessageType::Question,
            body: String::new(),
            evidence: Evidence::Inferred,
            refs: Vec::new(),
            urgent: false,
            reply_to: None,
            data_policy: DataPolicy::Unset,
            dedupe_key: None,
        }
    }
}

pub struct Mailbox {
    pub db: Rc<Database>,
    pub store: TaskStore,
    pub agents: Rc<dyn AgentMap>,
    pub reach: ReachFn,
}

impl Mailbox {
    /// `reach` maps an agent id to where data goes when that agent reads it.
    pub fn new<A, F>(db: Rc<Database>, store: TaskStore, agents: A, reach: F) -> Self
    where
        A: AgentMap + 'static,
        F: Fn(&str) -> Reach + 'static,
    {
        Self {
            db,
            store,
            agents: Rc::new(agents),
            reach: Rc::new(reach),
        }
    }

    fn is_agent(&self, agent_id: &str) -> bool {
        self.agents.get_agent(agent_id).is_some()
    }

    pub fn send(&self, options: SendOptions) -> Result<Message, MailboxError> {
        let SendOptions {
            task_id,
            sender,
            recipient,
            r#type,
            body,
            evidence,
            refs,
            urgent,
            reply_to,
            data_policy,
            dedupe_key,
        } = options;
        self.db.tx(|| -> Result<Message, MailboxError> {
            if let Some(dedupe_key) = &dedupe_key {
                let known = self
                    .db
                    .one("SELECT * FROM messages WHERE dedupe_key = ?", &[dedupe_key])?;
                if let Some(known) = known {
                    return message(&known);
                }
            }

            let task = self.store.get(&task_id)?;
            let job = self.store.job(&task.job_id)?;

            if !self.is_agent(&sender) && sender != HUMAN && sender != ORCHESTRATOR {
                return Err(MailboxError::refused(format!(
                    "unknown sender {}; use an agent id, {HUMAN} or {ORCHESTRATOR}",
                    compat::repr_str(&sender)
                )));
            }

            let resolved = self.resolve_recipient(&sender, &recipient)?;
            if resolved == sender {
                return Err(MailboxError::refused("you cannot send a message to yourself"));
            }

            if body.trim().is_empty() {
                return Err(MailboxError::refused("the body must not be blank"));
            }
            if body.chars().count() > MAX_BODY {
                return Err(MailboxError::refused(format!(
                    "the body is longer than {MAX_BODY} characters; shorten it"
                )));
            }
            let refs_list = refs;
            if refs_list.len() > MAX_REFS {
                return Err(MailboxError::refused(format!(
                    "at most {MAX_REFS} refs are allowed"
                )));
            }
            if refs_list
                .iter()
                .any(|reference| reference.chars().count() > MAX_REF)
            {
                return Err(MailboxError::refused(format!(
                    "each ref may be at most {MAX_REF} characters long"
                )));
            }
            if evidence == Evidence::Observed && refs_list.is_empty() {
                return Err(MailboxError::refused(
                    "observed evidence needs at least one ref saying where it was seen",
                ));
            }

            let parent: Option<Message> = match &reply_to {
                Some(reply_to) => {
                    let parent_row = self
                        .db
                        .one("SELECT * FROM messages WHERE id = ?", &[reply_to])?;
                    let Some(parent_row) = parent_row else {
                        return Err(MailboxError::refused(format!(
                            "there is no message {} to reply to",
                            compat::repr_str(reply_to)
                        )));
                    };
                    let parent = message(&parent_row)?;
                    if parent.job_id != job.id {
                        return Err(MailboxError::refused(
                            "you can only reply to a message of the same job",
                        ));
                    }
                    if sender != parent.sender && sender != parent.recipient {
                        return Err(MailboxError::refused(
                            "you can only reply to a message you sent or received",
                        ));
                    }
                    Some(parent)
                }
                None => None,
            };

            let owner = match &parent {
                Some(parent) => self.store.get(&parent.task_id)?,
                None => task,
            };

            let mut policy = inherit(owner.contract.data_policy, data_policy);
            if let Some(parent) = &parent {
                policy = strictest(&[policy, parent.data_policy]);
            }
            if self.is_agent(&resolved) {
                let verdict = judge((self.reach)(&resolved), policy, &job);
                if !verdict.allowed {
                    return Err(MailboxError::refused(format!(
                        "refused by data policy: {}",
                        verdict.reason
                    )));
                }
            }

            self.check_budget(
                &owner.id,
                &owner.contract.budget,
                &sender,
                &resolved,
                r#type,
                reply_to.as_deref(),
            )?;

            let message_id = new_id("m");
            let thread_id = match &parent {
                Some(parent) => parent.thread_id.clone(),
                None => message_id.clone(),
            };
            let at = now();
            let refs_json = compat::json_dumps(&json!(refs_list));
            insert_row(
                &self.db,
                "messages",
                &[
                    ("id", text(&message_id)),
                    ("job_id", text(&job.id)),
                    ("task_id", text(&owner.id)),
                    ("thread_id", text(&thread_id)),
                    ("reply_to", optional_text(reply_to.clone())),
                    ("sender", text(&sender)),
                    ("recipient", text(&resolved)),
                    ("type", text(r#type.as_str())),
                    ("body", text(&body)),
                    ("evidence", text(evidence.as_str())),
                    ("refs", text(refs_json)),
                    ("urgent", Value::Integer(if urgent { 1 } else { 0 })),
                    ("data_policy", text(policy.as_str())),
                    ("created_at", Value::Real(at)),
                    ("read_at", Value::Null),
                    ("acked_at", Value::Null),
                    ("dedupe_key", optional_text(dedupe_key.clone())),
                ],
            )?;
            self.db.event(
                "message.sent",
                EventAt {
                    job: Some(job.id.clone()),
                    task: Some(owner.id.clone()),
                    agent: Some(sender.clone()),
                },
                json!({
                    "id": message_id,
                    "recipient": resolved,
                    "type": r#type.as_str(),
                }),
            )?;
            let row = self
                .db
                .one("SELECT * FROM messages WHERE id = ?", &[&message_id])?
                .expect("the inserted message exists");
            message(&row)
        })
    }

    pub fn resolve_recipient(&self, sender: &str, recipient: &str) -> Result<String, MailboxError> {
        if recipient == HUMAN {
            return Ok(HUMAN.to_string());
        }
        if let Some(role) = recipient.strip_prefix("role:") {
            let mut candidates: Vec<AgentDef> = self
                .agents
                .all_agents()
                .into_iter()
                .filter(|agent| agent.role.as_str() == role && agent.id != sender)
                .collect();
            if candidates.is_empty() {
                return Err(MailboxError::refused(format!(
                    "no other agent has the role {}",
                    compat::repr_str(role)
                )));
            }
            let busy = self.store.busy_agents()?;
            candidates.sort_by(|a, b| {
                let a_busy = busy.contains(&a.id);
                let b_busy = busy.contains(&b.id);
                (a_busy, &a.id).cmp(&(b_busy, &b.id))
            });
            return Ok(candidates[0].id.clone());
        }
        if !self.is_agent(recipient) {
            return Err(MailboxError::refused(format!(
                "unknown recipient {}",
                compat::repr_str(recipient)
            )));
        }
        Ok(recipient.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn check_budget(
        &self,
        task_id: &str,
        budget: &Budget,
        sender: &str,
        recipient: &str,
        r#type: MessageType,
        reply_to: Option<&str>,
    ) -> Result<(), MailboxError> {
        if !self.is_agent(sender) || !self.is_agent(recipient) {
            return Ok(());
        }
        let rows = self.db.all(
            "SELECT * FROM messages WHERE task_id = ? ORDER BY created_at, id",
            &[&task_id],
        )?;
        let mut sent = Vec::with_capacity(rows.len());
        let mut index = HashMap::new();
        for row in &rows {
            let found = message(row)?;
            index.insert(found.id.clone(), sent.len());
            sent.push(found);
        }
        let mut answered: HashSet<String> = HashSet::new();
        let mut junior_count: i64 = 0;
        let mut premium_count: i64 = 0;
        for found in &sent {
            if !self.counts_for_budget(found, &sent, &index, &mut answered) {
                continue;
            }
            if (self.reach)(&found.recipient) == Reach::External {
                premium_count += 1;
            } else {
                junior_count += 1;
            }
        }

        let reply_key = reply_to.unwrap_or("");
        let question = index.get(reply_key).map(|position| &sent[*position]);
        if !answered.contains(reply_key) && Self::is_answer(r#type, sender, recipient, question) {
            return Ok(());
        }
        let (kind, count, limit) = if (self.reach)(recipient) == Reach::External {
            ("premium_messages", premium_count, budget.premium_messages)
        } else {
            ("junior_messages", junior_count, budget.junior_messages)
        };
        if count >= limit {
            return Err(MailboxError::refused(format!(
                "the {} budget for this task is used up ({count}/{limit}); ask a person or the orchestrator, or use another task",
                kind.replace('_', " ")
            )));
        }
        Ok(())
    }

    pub fn is_answer(
        r#type: MessageType,
        sender: &str,
        recipient: &str,
        question: Option<&Message>,
    ) -> bool {
        r#type == MessageType::Answer
            && question.is_some_and(|question| {
                NEEDS_TURN.contains(&question.r#type)
                    && question.sender == recipient
                    && question.recipient == sender
            })
    }

    pub fn counts_for_budget(
        &self,
        found: &Message,
        sent: &[Message],
        index: &HashMap<String, usize>,
        answered: &mut HashSet<String>,
    ) -> bool {
        if !self.is_agent(&found.sender) || !self.is_agent(&found.recipient) {
            return false;
        }
        let key = found.reply_to.as_deref().unwrap_or("");
        let question = index.get(key).map(|position| &sent[*position]);
        let is_answer = Self::is_answer(found.r#type, &found.sender, &found.recipient, question);
        if question.is_none() || question.is_some_and(|q| answered.contains(&q.id)) || !is_answer {
            return true;
        }
        if let Some(question) = question {
            answered.insert(question.id.clone());
        }
        false
    }

    pub fn inbox(
        &self,
        agent_id: &str,
        task_id: Option<&str>,
        unread_only: bool,
        mark_read: bool,
    ) -> Result<Vec<Message>, MailboxError> {
        let mut where_clauses = vec!["recipient = ?".to_string()];
        let mut args: Vec<String> = vec![agent_id.to_string()];
        if let Some(task_id) = task_id {
            where_clauses.push("task_id = ?".to_string());
            args.push(task_id.to_string());
        }
        if unread_only {
            where_clauses.push("read_at IS NULL".to_string());
        }
        let sql = format!(
            "SELECT * FROM messages WHERE {} ORDER BY created_at, id",
            where_clauses.join(" AND ")
        );
        let params: Vec<&dyn ToSql> = args.iter().map(|value| value as &dyn ToSql).collect();
        if !mark_read {
            let rows = self.db.all(&sql, &params)?;
            return rows.iter().map(message).collect();
        }
        self.db.tx(|| -> Result<Vec<Message>, MailboxError> {
            let rows = self.db.all(&sql, &params)?;
            let at = now();
            let mut result = Vec::with_capacity(rows.len());
            for row in &rows {
                let mut found = message(row)?;
                if found.read_at.is_none() {
                    self.db.execute(
                        "UPDATE messages SET read_at = ? WHERE id = ?",
                        &[&at, &found.id],
                    )?;
                    found.read_at = Some(at);
                }
                result.push(found);
            }
            Ok(result)
        })
    }

    pub fn mark_read<I, S>(&self, agent_id: &str, message_ids: I) -> Result<(), MailboxError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.db.tx(|| -> Result<(), MailboxError> {
            for message_id in message_ids {
                let at = now();
                self.db.execute(
                    "UPDATE messages SET read_at = ? WHERE id = ? AND recipient = ? AND read_at IS NULL",
                    &[&at, &message_id.as_ref(), &agent_id],
                )?;
            }
            Ok(())
        })
    }

    pub fn answered(&self, agent_id: &str, message_id: &str) -> Result<bool, MailboxError> {
        Ok(self
            .db
            .value::<i64>(
                "SELECT 1 FROM messages WHERE reply_to = ? AND sender = ? LIMIT 1",
                &[&message_id, &agent_id],
            )?
            .is_some())
    }

    pub fn reopen_unanswered(&self, agent_id: &str) -> Result<(), MailboxError> {
        self.db.tx(|| -> Result<(), MailboxError> {
            self.db.execute(
                "UPDATE messages SET read_at = NULL WHERE recipient = ? AND id IN (SELECT message_id FROM waits) AND NOT EXISTS (SELECT 1 FROM messages r WHERE r.reply_to = messages.id AND r.sender = ?)",
                &[&agent_id, &agent_id],
            )?;
            Ok(())
        })
    }

    pub fn thread(&self, task_id: &str, limit: i64) -> Result<Vec<Message>, MailboxError> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let rows = self.db.all(
            "SELECT * FROM messages WHERE task_id = ? ORDER BY created_at DESC, id DESC LIMIT ?",
            &[&task_id, &limit],
        )?;
        let mut messages = Vec::with_capacity(rows.len());
        for row in rows.iter().rev() {
            messages.push(message(row)?);
        }
        Ok(messages)
    }

    pub fn ack(&self, agent_id: &str, message_id: &str) -> Result<(), MailboxError> {
        self.db.tx(|| -> Result<(), MailboxError> {
            let row = self.db.one(
                "SELECT recipient, read_at, acked_at FROM messages WHERE id = ?",
                &[&message_id],
            )?;
            let Some(row) = row else {
                return Err(MailboxError::refused(format!(
                    "message {} was not sent to {agent_id}",
                    compat::repr_str(message_id)
                )));
            };
            let recipient: String = row.get("recipient");
            if recipient != agent_id {
                return Err(MailboxError::refused(format!(
                    "message {} was not sent to {agent_id}",
                    compat::repr_str(message_id)
                )));
            }
            let acked_at: Option<f64> = row.get("acked_at");
            if acked_at.is_some() {
                return Ok(());
            }
            let read_at: Option<f64> = row.get("read_at");
            let at = now();
            let read_at = read_at.unwrap_or(at);
            self.db.execute(
                "UPDATE messages SET read_at = ?, acked_at = ? WHERE id = ? AND recipient = ?",
                &[&read_at, &at, &message_id, &agent_id],
            )?;
            Ok(())
        })
    }

    pub fn wait_for_answer(
        &self,
        task_id: &str,
        agent_id: &str,
        message_id: &str,
        seconds: f64,
    ) -> Result<(), MailboxError> {
        self.db.tx(|| -> Result<(), MailboxError> {
            self.store.get(task_id)?;
            let row = self
                .db
                .one("SELECT sender, recipient FROM messages WHERE id = ?", &[&message_id])?;
            let recipient: String = match row {
                Some(row) if row.get::<String>("sender") == agent_id => row.get("recipient"),
                _ => {
                    return Err(MailboxError::refused(format!(
                        "you can only wait for an answer to a message you sent ({message_id})"
                    )));
                }
            };
            if recipient == HUMAN {
                return Err(MailboxError::refused(
                    "you cannot wait for an answer from a person through the mailbox",
                ));
            }
            if !self.is_agent(&recipient) {
                return Err(MailboxError::refused(format!(
                    "message {} was not sent to another agent",
                    compat::repr_str(message_id)
                )));
            }

            let mut stack = vec![recipient.clone()];
            let mut visited: HashSet<String> = HashSet::new();
            while let Some(current) = stack.pop() {
                if current == agent_id {
                    return Err(MailboxError::circular(format!(
                        "{recipient} is already waiting for an answer from {agent_id}; answer the open question first"
                    )));
                }
                if !visited.insert(current.clone()) {
                    continue;
                }
                let waits = self.db.all(
                    "SELECT on_agent FROM waits WHERE agent_id = ? AND on_agent IS NOT NULL",
                    &[&current],
                )?;
                for wait in &waits {
                    let on_agent: String = wait.get("on_agent");
                    stack.push(on_agent);
                }
            }

            let at = now();
            self.db.execute("DELETE FROM waits WHERE task_id = ?", &[&task_id])?;
            insert_row(
                &self.db,
                "waits",
                &[
                    ("task_id", text(task_id)),
                    ("agent_id", text(agent_id)),
                    ("on_agent", text(&recipient)),
                    ("message_id", text(message_id)),
                    ("on_task", Value::Null),
                    ("created_at", Value::Real(at)),
                    ("expires_at", Value::Real(at + seconds)),
                ],
            )?;
            Ok(())
        })
    }

    pub fn wait_for_task(
        &self,
        task_id: &str,
        agent_id: &str,
        on_task: &str,
        seconds: f64,
    ) -> Result<(), MailboxError> {
        self.db.tx(|| -> Result<(), MailboxError> {
            let task = self.store.get(task_id)?;
            let target = self.store.get(on_task)?;
            if target.job_id != task.job_id {
                return Err(MailboxError::refused(
                    "you can only wait for a task of the same job",
                ));
            }
            if on_task == task_id {
                return Err(MailboxError::circular(format!(
                    "{task_id} cannot wait for itself"
                )));
            }

            let mut stack = vec![on_task.to_string()];
            let mut visited: HashSet<String> = HashSet::new();
            while let Some(current) = stack.pop() {
                if current == task_id {
                    return Err(MailboxError::circular(format!(
                        "waiting for {on_task} would make {task_id} wait for itself in a circle"
                    )));
                }
                if !visited.insert(current.clone()) {
                    continue;
                }
                let state = self
                    .db
                    .value::<String>("SELECT state FROM tasks WHERE id = ?", &[&current])?;
                let terminal = state
                    .as_deref()
                    .and_then(|value| TaskState::from_str(value).ok())
                    .is_some_and(|state| states::TERMINAL.contains(&state));
                if terminal {
                    continue;
                }
                let deps = self.db.all(
                    "SELECT depends_on FROM task_deps WHERE task_id = ?",
                    &[&current],
                )?;
                for dep in &deps {
                    let depends_on: String = dep.get("depends_on");
                    stack.push(depends_on);
                }
                let waits = self.db.all(
                    "SELECT on_task FROM waits WHERE task_id = ? AND on_task IS NOT NULL",
                    &[&current],
                )?;
                for wait in &waits {
                    let waiting_on: String = wait.get("on_task");
                    stack.push(waiting_on);
                }
            }

            let at = now();
            self.db.execute("DELETE FROM waits WHERE task_id = ?", &[&task_id])?;
            insert_row(
                &self.db,
                "waits",
                &[
                    ("task_id", text(task_id)),
                    ("agent_id", text(agent_id)),
                    ("on_agent", Value::Null),
                    ("message_id", Value::Null),
                    ("on_task", text(on_task)),
                    ("created_at", Value::Real(at)),
                    ("expires_at", Value::Real(at + seconds)),
                ],
            )?;
            Ok(())
        })
    }

    pub fn pending_turns(
        &self,
        batch_window: f64,
        batch_size: i64,
    ) -> Result<Vec<PendingTurn>, MailboxError> {
        let marks = vec!["?"; NEEDS_TURN.len()].join(", ");
        let sql = format!(
            "SELECT m.* FROM messages m JOIN jobs j ON j.id = m.job_id WHERE m.read_at IS NULL AND j.state = 'ACTIVE' AND m.type IN ({marks}) ORDER BY m.created_at, m.id"
        );
        let type_names: Vec<&str> = NEEDS_TURN.iter().map(|kind| kind.as_str()).collect();
        let params: Vec<&dyn ToSql> = type_names
            .iter()
            .map(|value| value as &dyn ToSql)
            .collect();
        let rows = self.db.all(&sql, &params)?;
        let mut groups: Vec<(String, String, Vec<Message>)> = Vec::new();
        let mut positions: HashMap<(String, String), usize> = HashMap::new();
        for row in &rows {
            let found = message(row)?;
            if !self.is_agent(&found.recipient) {
                continue;
            }
            let key = (found.recipient.clone(), found.job_id.clone());
            if let Some(position) = positions.get(&key) {
                groups[*position].2.push(found);
            } else {
                positions.insert(key, groups.len());
                groups.push((found.recipient.clone(), found.job_id.clone(), vec![found]));
            }
        }

        let mut turns = Vec::with_capacity(groups.len());
        for (agent_id, job_id, messages) in groups {
            let oldest = &messages[0];
            let mut due_at = oldest.created_at;
            if (self.reach)(&agent_id) == Reach::External
                && !messages.iter().any(|found| found.urgent)
                && (messages.len() as i64) < batch_size
            {
                due_at = oldest.created_at + batch_window;
            }
            turns.push(PendingTurn {
                agent_id,
                job_id,
                messages,
                due_at,
            });
        }
        turns.sort_by(|a, b| a.due_at.partial_cmp(&b.due_at).unwrap_or(std::cmp::Ordering::Equal));
        Ok(turns)
    }
}

pub struct Decisions {
    pub db: Rc<Database>,
    pub store: TaskStore,
}

impl Decisions {
    pub fn new(db: Rc<Database>, store: TaskStore) -> Self {
        Self { db, store }
    }

    pub fn record(
        &self,
        job_id: &str,
        author: &str,
        title: &str,
        body: &str,
        task_id: Option<&str>,
        data_policy: DataPolicy,
        supersedes: Option<&str>,
    ) -> Result<Decision, MailboxError> {
        self.db.tx(|| -> Result<Decision, MailboxError> {
            let job = self.store.job(job_id)?;
            let mut parent_policy = job.data_policy;
            if let Some(task_id) = task_id {
                parent_policy = self.store.get(task_id)?.contract.data_policy;
            }
            if let Some(supersedes) = supersedes {
                let row = self
                    .db
                    .one("SELECT job_id FROM decisions WHERE id = ?", &[&supersedes])?;
                let missing = match row {
                    Some(row) => row.get::<String>("job_id") != job_id,
                    None => true,
                };
                if missing {
                    return Err(MailboxError::Invalid(format!(
                        "there is no decision {} of this job to supersede",
                        compat::repr_str(supersedes)
                    )));
                }
            }
            let policy = inherit(parent_policy, data_policy);
            let decision_id = new_id("d");
            insert_row(
                &self.db,
                "decisions",
                &[
                    ("id", text(&decision_id)),
                    ("job_id", text(job_id)),
                    ("task_id", optional_text(task_id.map(str::to_string))),
                    ("author", text(author)),
                    ("title", text(title)),
                    ("body", text(body)),
                    ("data_policy", text(policy.as_str())),
                    ("supersedes", optional_text(supersedes.map(str::to_string))),
                    ("created_at", Value::Real(now())),
                ],
            )?;
            self.db.event(
                "decision.recorded",
                EventAt {
                    job: Some(job_id.to_string()),
                    task: task_id.map(str::to_string),
                    agent: Some(author.to_string()),
                },
                json!({
                    "id": decision_id,
                    "title": title,
                    "data_policy": policy.as_str(),
                }),
            )?;
            let row = self
                .db
                .one("SELECT * FROM decisions WHERE id = ?", &[&decision_id])?
                .expect("the inserted decision exists");
            decision(&row)
        })
    }

    pub fn list(
        &self,
        job_id: &str,
        reach: Reach,
        current_only: bool,
    ) -> Result<Vec<Decision>, MailboxError> {
        let job = self.store.job(job_id)?;
        let rows = self.db.all(
            "SELECT * FROM decisions WHERE job_id = ? ORDER BY created_at, id",
            &[&job_id],
        )?;
        let superseded: HashSet<String> = rows
            .iter()
            .filter_map(|row| row.get::<Option<String>>("supersedes"))
            .collect();
        let mut result = Vec::new();
        for row in &rows {
            let found = decision(row)?;
            if current_only && superseded.contains(&found.id) {
                continue;
            }
            if !judge(reach, found.data_policy, &job).allowed {
                continue;
            }
            result.push(found);
        }
        Ok(result)
    }
}
