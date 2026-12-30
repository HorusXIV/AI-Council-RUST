//! Python module: `orchestrator/store.py`.
//!
//! Jobs, tasks, dependencies, leases and attempts. Every change is one transaction and leaves an event.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::types::Value;
use rusqlite::ToSql;
use serde_json::{json, Value as JsonValue};

use crate::compat;
use crate::db::{Database, DbError, EventAt, Row};
use crate::models::{
    new_id, now, Author, Budget, DataPolicy, Job, JobState, Level, Outcome, PullState, Task,
    TaskContract, TaskGraph, TaskKind, TaskState, Usage, ValidationReport, HELP, INTERNAL,
};
use crate::orchestrator::states;
use crate::security::policy::inherit;

pub use crate::models::TaskState as S;

pub const MAX_DEPTH: i64 = 2;
pub const MAX_INTERRUPTIONS: i64 = 5;
pub const MAX_REASON: usize = 6000;

static GOING: LazyLock<HashSet<TaskState>> = LazyLock::new(|| {
    TaskState::ALL
        .iter()
        .copied()
        .filter(|state| {
            !states::TERMINAL.contains(state)
                && *state != TaskState::NeedsHelp
                && *state != TaskState::NeedsApproval
        })
        .collect()
});

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct DelegationRefused(pub String);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    IllegalTransition(#[from] states::IllegalTransition),
    #[error(transparent)]
    DelegationRefused(#[from] DelegationRefused),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
}

/// The extra columns that `transition` and `start_over` may set besides state and reason.
#[derive(Clone, Debug, Default)]
pub struct TaskFields {
    pub agent_id: Option<Option<String>>,
    pub lease_owner: Option<Option<String>>,
    pub lease_expires: Option<Option<f64>>,
    pub attempts: Option<i64>,
    pub spent_before: Option<i64>,
    pub not_before: Option<f64>,
    pub interruptions: Option<i64>,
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

fn invalid(error: impl ToString) -> StoreError {
    StoreError::Invalid(error.to_string())
}

fn parse_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, StoreError> {
    let value: JsonValue = serde_json::from_str(text).map_err(invalid)?;
    crate::models::parse(value).map_err(invalid)
}

fn task_from_row(row: &Row) -> Result<Task, StoreError> {
    let contract_text: String = row.get("contract");
    let contract: TaskContract = parse_json(&contract_text)?;
    let state_text: String = row.get("state");
    let state = TaskState::from_str(&state_text).map_err(invalid)?;
    Ok(Task {
        id: row.get("id"),
        job_id: row.get("job_id"),
        parent_id: row.get("parent_id"),
        depth: row.get("depth"),
        contract,
        state,
        reason: row.get("reason"),
        priority: row.get("priority"),
        agent_id: row.get("agent_id"),
        attempts: row.get("attempts"),
        interruptions: row.get("interruptions"),
        spent_before: row.get("spent_before"),
        not_before: row.get("not_before"),
        lease_owner: row.get("lease_owner"),
        lease_expires: row.get("lease_expires"),
        commit: row.get("commit"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn job_from_row(row: &Row) -> Result<Job, StoreError> {
    let tools_text: String = row.get("tools");
    let tools: Vec<String> = serde_json::from_str(&tools_text).map_err(invalid)?;
    let policy_text: String = row.get("data_policy");
    let data_policy = DataPolicy::from_str(&policy_text).map_err(invalid)?;
    let state_text: String = row.get("state");
    let state = JobState::from_str(&state_text).map_err(invalid)?;
    Ok(Job {
        id: row.get("id"),
        project: row.get("project"),
        objective: row.get("objective"),
        mode: row.get("mode"),
        source_repo: row.get("source_repo"),
        base_commit: row.get("base_commit"),
        data_policy,
        fhnw_eligible: row.get::<i64>("fhnw_eligible") != 0,
        github: row.get::<i64>("github") != 0,
        copilot: row.get::<i64>("copilot") != 0,
        tools,
        state,
        deadline: row.get("deadline"),
        created_at: row.get("created_at"),
    })
}

fn limit(mine: Option<i64>, theirs: Option<i64>) -> Option<i64> {
    match (mine, theirs) {
        (None, other) => other,
        (other, None) => other,
        (Some(mine), Some(theirs)) => Some(mine.min(theirs)),
    }
}

fn deadline_limit(first: Option<f64>, second: Option<f64>) -> Option<f64> {
    let values: Vec<f64> = [first, second]
        .into_iter()
        .flatten()
        .filter(|value| *value != 0.0)
        .collect();
    values.into_iter().reduce(f64::min)
}

fn risk_rank(level: Level) -> usize {
    match level {
        Level::Low => 0,
        Level::Medium => 1,
        Level::High => 2,
    }
}

pub struct TaskStore {
    pub db: Rc<Database>,
}

impl TaskStore {
    pub fn new(db: Rc<Database>) -> Self {
        Self { db }
    }

    // -- jobs ---------------------------------------------------------------------------------------

    pub fn create_job(&self, job: Job) -> Result<Job, StoreError> {
        self.db.tx(|| -> Result<(), StoreError> {
            let tools = compat::json_dumps(&json!(&job.tools));
            let values = [
                ("id", text(&job.id)),
                ("project", text(&job.project)),
                ("objective", text(&job.objective)),
                ("mode", text(&job.mode)),
                ("source_repo", text(&job.source_repo)),
                ("base_commit", text(&job.base_commit)),
                ("data_policy", text(job.data_policy.as_str())),
                ("fhnw_eligible", Value::Integer(job.fhnw_eligible as i64)),
                ("github", Value::Integer(job.github as i64)),
                ("copilot", Value::Integer(job.copilot as i64)),
                ("tools", text(tools)),
                ("state", text(job.state.as_str())),
                ("deadline", optional_float(job.deadline)),
                ("created_at", Value::Real(job.created_at)),
            ];
            insert_row(&self.db, "jobs", &values)?;
            self.db.event(
                "job.created",
                EventAt {
                    job: Some(job.id.clone()),
                    task: None,
                    agent: None,
                },
                json!({
                    "objective": job.objective,
                    "data_policy": job.data_policy,
                }),
            )?;
            Ok(())
        })?;
        Ok(job)
    }

    pub fn job(&self, job_id: &str) -> Result<Job, StoreError> {
        let row = self
            .db
            .one("SELECT * FROM jobs WHERE id = ?", &[&job_id])?;
        let row = row.ok_or_else(|| StoreError::NotFound(format!("no such job: {job_id}")))?;
        job_from_row(&row)
    }

    pub fn jobs(&self) -> Result<Vec<Job>, StoreError> {
        self.db
            .all("SELECT * FROM jobs ORDER BY created_at", &[])?
            .iter()
            .map(job_from_row)
            .collect()
    }

    pub fn set_job_state(&self, job_id: &str, state: JobState) -> Result<(), StoreError> {
        self.db.tx(|| -> Result<(), StoreError> {
            self.db.execute(
                "UPDATE jobs SET state = ? WHERE id = ?",
                &[&state.as_str(), &job_id],
            )?;
            self.db.event(
                "job.state",
                EventAt {
                    job: Some(job_id.to_string()),
                    task: None,
                    agent: None,
                },
                json!({"state": state}),
            )?;
            Ok(())
        })
    }

    pub fn cancel_job(&self, job_id: &str, reason: &str) -> Result<(), StoreError> {
        self.db.tx(|| -> Result<(), StoreError> {
            for task in self.tasks(Some(job_id), &[])? {
                if !states::TERMINAL.contains(&task.state) {
                    self.transition(&task.id, TaskState::Cancelled, reason, TaskFields::default())?;
                }
            }
            self.set_job_state(job_id, JobState::Cancelled)?;
            let closed = PullState::Closed.as_str();
            let person = PullState::Person.as_str();
            let at = now();
            self.db.execute(
                "UPDATE pull_requests SET state = iif(number IS NULL, ?, ?), note = ?, since = ? WHERE job_id = ? AND state NOT IN ('person', 'merged', 'closed')",
                &[&closed, &person, &"the job was cancelled", &at, &job_id],
            )?;
            Ok(())
        })
    }

    // -- submitting ---------------------------------------------------------------------------------

    /// Store a whole task graph or nothing. Returns the task id for each key of the graph.
    pub fn submit(
        &self,
        job_id: &str,
        graph: &TaskGraph,
    ) -> Result<HashMap<String, String>, StoreError> {
        let job = self.job(job_id)?;
        let mut ids: HashMap<String, String> = HashMap::new();
        for spec in &graph.tasks {
            ids.insert(spec.key.clone(), new_id("t"));
        }
        self.db.tx(|| -> Result<(), StoreError> {
            for spec in &graph.tasks {
                let contract = TaskContract {
                    data_policy: inherit(job.data_policy, spec.contract.data_policy),
                    deadline: deadline_limit(job.deadline, spec.contract.deadline),
                    ..spec.contract.clone()
                };
                let id = ids
                    .get(&spec.key)
                    .expect("task id was made for every key");
                self.insert_task(
                    id,
                    job_id,
                    &contract,
                    None,
                    0,
                    spec.priority,
                    None,
                    0.0,
                )?;
            }
            for spec in &graph.tasks {
                let mut deps = Vec::with_capacity(spec.depends_on.len());
                for dep in &spec.depends_on {
                    let dep_id = ids.get(dep).ok_or_else(|| {
                        StoreError::NotFound(format!("no such task key: {dep}"))
                    })?;
                    deps.push(dep_id.clone());
                }
                let id = ids
                    .get(&spec.key)
                    .expect("task id was made for every key");
                self.link(id, &deps)?;
            }
            Ok(())
        })?;
        Ok(ids)
    }

    /// A child task requested by an agent. It can only ever have less authority than its parent.
    pub fn delegate(
        &self,
        parent_id: &str,
        contract: &TaskContract,
        dedupe_key: &str,
        by: &str,
        depends_on: Option<&[String]>,
    ) -> Result<Task, StoreError> {
        let deps = depends_on.unwrap_or(&[]);
        self.db.tx(|| -> Result<Task, StoreError> {
            if let Some(known) = self.db.value::<String>(
                "SELECT id FROM tasks WHERE dedupe_key = ?",
                &[&dedupe_key],
            )? {
                return self.get(&known);
            }
            let parent = self.get(parent_id)?;
            let limits = &parent.contract.budget;
            if states::TERMINAL.contains(&parent.state) {
                return Err(DelegationRefused("the parent task has already ended".to_string()).into());
            }
            if parent.depth + 1 > MAX_DEPTH {
                return Err(DelegationRefused(format!(
                    "delegation is limited to a depth of {MAX_DEPTH}"
                ))
                .into());
            }
            let children = self
                .db
                .value::<i64>(
                    "SELECT count(*) FROM tasks WHERE parent_id = ? AND json_extract(contract, '$.kind') NOT IN ('review', 'reply', 'advice', 'rescue')",
                    &[&parent_id],
                )?
                .unwrap_or(0);
            if children >= limits.max_children {
                return Err(DelegationRefused(format!(
                    "this task may delegate at most {} tasks",
                    limits.max_children
                ))
                .into());
            }
            let wide: Vec<&String> = contract
                .permitted_paths
                .iter()
                .filter(|path| !is_narrower(path, &parent.contract.permitted_paths))
                .collect();
            if !wide.is_empty() {
                let joined = wide
                    .iter()
                    .map(|path| path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(
                    DelegationRefused(format!("paths outside the parent's scope: {joined}")).into(),
                );
            }
            for dep in deps {
                if self.get(dep)?.job_id != parent.job_id {
                    return Err(DelegationRefused(format!("{dep} belongs to another job")).into());
                }
            }
            let budget = Budget {
                max_attempts: limit(
                    Some(contract.budget.max_attempts),
                    Some(limits.max_attempts),
                )
                .expect("both limits are set"),
                turn_timeout: limit(Some(contract.budget.turn_timeout), Some(limits.turn_timeout))
                    .expect("both limits are set"),
                max_tokens: limit(contract.budget.max_tokens, limits.max_tokens),
                max_requests: limit(contract.budget.max_requests, limits.max_requests),
                junior_messages: limit(
                    Some(contract.budget.junior_messages),
                    Some(limits.junior_messages),
                )
                .expect("both limits are set"),
                premium_messages: limit(
                    Some(contract.budget.premium_messages),
                    Some(limits.premium_messages),
                )
                .expect("both limits are set"),
                max_children: limit(
                    Some(contract.budget.max_children),
                    Some(limits.max_children),
                )
                .expect("both limits are set"),
            };
            let risk = if risk_rank(parent.contract.risk) >= risk_rank(contract.risk) {
                parent.contract.risk
            } else {
                contract.risk
            };
            let acceptance: BTreeSet<String> = parent
                .contract
                .acceptance_paths
                .iter()
                .chain(contract.acceptance_paths.iter())
                .cloned()
                .collect();
            let child = TaskContract {
                budget,
                data_policy: inherit(parent.contract.data_policy, contract.data_policy),
                risk,
                acceptance_paths: acceptance.into_iter().collect(),
                deadline: deadline_limit(parent.contract.deadline, contract.deadline),
                ..contract.clone()
            };
            self.child(&parent, &child, dedupe_key, by, deps, 0.0)
        })
    }

    /// A turn created by the orchestrator itself around a task; it does not use up delegation limits.
    pub fn internal(
        &self,
        parent_id: &str,
        contract: &TaskContract,
        dedupe_key: &str,
        not_before: Option<f64>,
    ) -> Result<Task, StoreError> {
        if !INTERNAL.contains(&contract.kind) {
            let kinds = INTERNAL
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(StoreError::Invalid(format!(
                "only {kinds} tasks are internal"
            )));
        }
        self.db.tx(|| -> Result<Task, StoreError> {
            if let Some(known) = self.db.value::<String>(
                "SELECT id FROM tasks WHERE dedupe_key = ?",
                &[&dedupe_key],
            )? {
                return self.get(&known);
            }
            let parent = self.get(parent_id)?;
            self.child(
                &parent,
                contract,
                dedupe_key,
                "orchestrator",
                &[],
                not_before.unwrap_or(0.0),
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn child(
        &self,
        parent: &Task,
        contract: &TaskContract,
        dedupe: &str,
        by: &str,
        deps: &[String],
        not_before: f64,
    ) -> Result<Task, StoreError> {
        let task_id = new_id("t");
        self.insert_task(
            &task_id,
            &parent.job_id,
            contract,
            Some(&parent.id),
            parent.depth + 1,
            parent.priority + 1,
            Some(dedupe),
            not_before,
        )?;
        self.db.event(
            "task.delegated",
            EventAt {
                job: Some(parent.job_id.clone()),
                task: Some(task_id.clone()),
                agent: Some(by.to_string()),
            },
            json!({"parent": parent.id}),
        )?;
        self.link(&task_id, deps)?;
        self.get(&task_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_task(
        &self,
        task_id: &str,
        job_id: &str,
        contract: &TaskContract,
        parent_id: Option<&str>,
        depth: i64,
        priority: i64,
        dedupe_key: Option<&str>,
        not_before: f64,
    ) -> Result<(), StoreError> {
        let at = now();
        let contract_json = serde_json::to_string(contract).map_err(invalid)?;
        let mut values = vec![
            ("id", text(task_id)),
            ("job_id", text(job_id)),
            ("contract", text(contract_json)),
            ("state", text(TaskState::Pending.as_str())),
            ("depth", Value::Integer(depth)),
            ("priority", Value::Integer(priority)),
            ("not_before", Value::Real(not_before)),
            ("created_at", Value::Real(at)),
            ("updated_at", Value::Real(at)),
        ];
        if let Some(parent_id) = parent_id {
            values.push(("parent_id", text(parent_id)));
        }
        if let Some(dedupe_key) = dedupe_key {
            values.push(("dedupe_key", text(dedupe_key)));
        }
        insert_row(&self.db, "tasks", &values)?;
        self.db.event(
            "task.created",
            EventAt {
                job: Some(job_id.to_string()),
                task: Some(task_id.to_string()),
                agent: None,
            },
            json!({"objective": contract.objective}),
        )?;
        Ok(())
    }

    fn link(&self, task_id: &str, deps: &[String]) -> Result<(), StoreError> {
        for dep in deps {
            insert_row(
                &self.db,
                "task_deps",
                &[("task_id", text(task_id)), ("depends_on", text(dep))],
            )?;
        }
        let new = if deps.is_empty() {
            TaskState::Ready
        } else {
            TaskState::WaitingDependency
        };
        self.transition(task_id, new, "", TaskFields::default())?;
        Ok(())
    }

    // -- reading ------------------------------------------------------------------------------------

    pub fn get(&self, task_id: &str) -> Result<Task, StoreError> {
        let row = self
            .db
            .one("SELECT * FROM tasks WHERE id = ?", &[&task_id])?;
        let row = row.ok_or_else(|| StoreError::NotFound(format!("no such task: {task_id}")))?;
        task_from_row(&row)
    }

    pub fn tasks(
        &self,
        job_id: Option<&str>,
        in_states: &[TaskState],
    ) -> Result<Vec<Task>, StoreError> {
        let mut where_clauses = vec!["1".to_string()];
        let mut job_value: Option<String> = None;
        if let Some(job_id) = job_id {
            if !job_id.is_empty() {
                where_clauses.push("job_id = ?".to_string());
                job_value = Some(job_id.to_string());
            }
        }
        if !in_states.is_empty() {
            let marks = vec!["?"; in_states.len()].join(", ");
            where_clauses.push(format!("state IN ({marks})"));
        }
        let sql = format!(
            "SELECT * FROM tasks WHERE {} ORDER BY priority DESC, created_at, id",
            where_clauses.join(" AND ")
        );
        let state_names: Vec<&str> = in_states.iter().map(|state| state.as_str()).collect();
        let mut params: Vec<&dyn ToSql> = Vec::new();
        if let Some(ref job_id) = job_value {
            params.push(job_id);
        }
        for state in &state_names {
            params.push(state);
        }
        self.db
            .all(&sql, &params)?
            .iter()
            .map(task_from_row)
            .collect()
    }

    pub fn dependencies(&self, task_id: &str) -> Result<Vec<Task>, StoreError> {
        let rows = self.db.all(
            "SELECT depends_on FROM task_deps WHERE task_id = ? ORDER BY depends_on",
            &[&task_id],
        )?;
        let mut tasks = Vec::with_capacity(rows.len());
        for row in rows {
            let dep: String = row.get(0);
            tasks.push(self.get(&dep)?);
        }
        Ok(tasks)
    }

    pub fn dispatchable(&self) -> Result<Vec<Task>, StoreError> {
        let at = now();
        self.db
            .all(
                "SELECT t.* FROM tasks t JOIN jobs j ON j.id = t.job_id WHERE t.state = 'READY' AND j.state = 'ACTIVE' AND t.not_before <= ? ORDER BY t.priority DESC, t.created_at, t.id",
                &[&at],
            )?
            .iter()
            .map(task_from_row)
            .collect()
    }

    pub fn busy_agents(&self) -> Result<HashSet<String>, StoreError> {
        let rows = self
            .db
            .all("SELECT agent_id FROM tasks WHERE state = 'RUNNING'", &[])?;
        Ok(rows.iter().map(|row| row.get::<String>(0)).collect())
    }

    /// What counts towards the budget of the task.
    pub fn usage(&self, task_id: &str) -> Result<Usage, StoreError> {
        let row = self.db.one(
            "SELECT coalesce(sum(requests), 0), coalesce(sum(input_tokens), 0), coalesce(sum(output_tokens), 0) FROM attempts WHERE task_id = ? AND number > (SELECT spent_before FROM tasks WHERE id = ?)",
            &[&task_id, &task_id],
        )?;
        let row = row.ok_or_else(|| StoreError::Invalid("usage query returned no row".to_string()))?;
        Ok(Usage {
            requests: row.get(0),
            input_tokens: row.get(1),
            output_tokens: row.get(2),
        })
    }

    // -- state --------------------------------------------------------------------------------------

    /// Those of all its tasks, whatever became of them: their results can be in the files or in other tasks.
    pub fn policies(&self, job_id: &str) -> Result<Vec<DataPolicy>, StoreError> {
        let rows = self.db.all(
            "SELECT DISTINCT json_extract(contract, '$.data_policy') FROM tasks WHERE job_id = ?",
            &[&job_id],
        )?;
        let mut policies = Vec::with_capacity(rows.len());
        for row in rows {
            let value: String = row.get(0);
            policies.push(DataPolicy::from_str(&value).map_err(invalid)?);
        }
        Ok(policies)
    }

    /// Move a task to another state. Leaving a leased state always gives up the lease.
    pub fn transition(
        &self,
        task_id: &str,
        new: TaskState,
        reason: &str,
        fields: TaskFields,
    ) -> Result<Task, StoreError> {
        self.db.tx(|| -> Result<Task, StoreError> {
            let task = self.get(task_id)?;
            states::check(task.state, new)?;
            let event_agent = match fields.agent_id.as_ref() {
                Some(Some(agent)) if !agent.is_empty() => Some(agent.clone()),
                _ => task.agent_id.clone(),
            };
            let mut fields = fields;
            if !states::LEASED.contains(&new) {
                fields.lease_owner = Some(None);
                fields.lease_expires = Some(None);
            }
            let reason = redact(reason);
            let stored_reason: String = reason.chars().take(MAX_REASON).collect();
            let mut columns: Vec<&str> = Vec::new();
            let mut values: Vec<Value> = Vec::new();
            if let Some(value) = fields.agent_id {
                columns.push("agent_id");
                values.push(optional_text(value));
            }
            if let Some(value) = fields.lease_owner {
                columns.push("lease_owner");
                values.push(optional_text(value));
            }
            if let Some(value) = fields.lease_expires {
                columns.push("lease_expires");
                values.push(optional_float(value));
            }
            if let Some(value) = fields.attempts {
                columns.push("attempts");
                values.push(Value::Integer(value));
            }
            if let Some(value) = fields.spent_before {
                columns.push("spent_before");
                values.push(Value::Integer(value));
            }
            if let Some(value) = fields.not_before {
                columns.push("not_before");
                values.push(Value::Real(value));
            }
            if let Some(value) = fields.interruptions {
                columns.push("interruptions");
                values.push(Value::Integer(value));
            }
            columns.push("state");
            values.push(text(new.as_str()));
            columns.push("reason");
            values.push(text(stored_reason));
            columns.push("updated_at");
            values.push(Value::Real(now()));
            let sets = columns
                .iter()
                .map(|column| format!("\"{column}\" = ?"))
                .collect::<Vec<_>>()
                .join(", ");
            let id = task_id.to_string();
            let mut params: Vec<&dyn ToSql> = values
                .iter()
                .map(|value| value as &dyn ToSql)
                .collect();
            params.push(&id);
            self.db
                .execute(&format!("UPDATE tasks SET {sets} WHERE id = ?"), &params)?;
            if states::TERMINAL.contains(&new) {
                self.db.execute(
                    "DELETE FROM waits WHERE task_id = ?",
                    &[&task_id],
                )?;
            }
            self.db.event(
                "task.state",
                EventAt {
                    job: Some(task.job_id.clone()),
                    task: Some(task_id.to_string()),
                    agent: event_agent,
                },
                json!({
                    "old": task.state,
                    "new": new,
                    "reason": reason,
                }),
            )?;
            self.get(task_id)
        })
    }

    /// Begin again with a fresh budget; what was used before stays in the records.
    pub fn start_over(
        &self,
        task_id: &str,
        reason: &str,
        fields: TaskFields,
    ) -> Result<Task, StoreError> {
        self.db.tx(|| -> Result<Task, StoreError> {
            let last = self
                .db
                .value::<i64>(
                    "SELECT coalesce(max(number), 0) FROM attempts WHERE task_id = ?",
                    &[&task_id],
                )?
                .unwrap_or(0);
            let mut fields = fields;
            fields.attempts = Some(0);
            fields.spent_before = Some(last);
            self.transition(task_id, TaskState::Ready, reason, fields)
        })
    }

    /// Replace the contract of a task. Only for the office itself; it checks before what may change.
    pub fn amend(&self, task_id: &str, contract: &TaskContract) -> Result<(), StoreError> {
        self.db.tx(|| -> Result<(), StoreError> {
            let json = serde_json::to_string(contract).map_err(invalid)?;
            self.db.execute(
                "UPDATE tasks SET contract = ? WHERE id = ?",
                &[&json, &task_id],
            )?;
            Ok(())
        })
    }

    /// Give a READY task to an agent. Returns the attempt id, or None if someone else was faster.
    pub fn claim(
        &self,
        task_id: &str,
        agent_id: &str,
        provider: &str,
        owner: &str,
        lease: f64,
    ) -> Result<Option<String>, StoreError> {
        self.db.tx(|| -> Result<Option<String>, StoreError> {
            let task = self.get(task_id)?;
            let busy = self.db.value::<i64>(
                "SELECT 1 FROM tasks WHERE state = 'RUNNING' AND agent_id = ?",
                &[&agent_id],
            )?;
            if task.state != TaskState::Ready || busy.is_some() {
                return Ok(None);
            }
            self.transition(
                task_id,
                TaskState::Running,
                "",
                TaskFields {
                    agent_id: Some(Some(agent_id.to_string())),
                    lease_owner: Some(Some(owner.to_string())),
                    lease_expires: Some(Some(now() + lease)),
                    ..Default::default()
                },
            )?;
            self.db
                .execute("DELETE FROM waits WHERE task_id = ?", &[&task_id])?;
            let attempt = new_id("a");
            let number = self
                .db
                .value::<i64>(
                    "SELECT count(*) + 1 FROM attempts WHERE task_id = ?",
                    &[&task_id],
                )?
                .unwrap_or(1);
            insert_row(
                &self.db,
                "attempts",
                &[
                    ("id", text(&attempt)),
                    ("task_id", text(task_id)),
                    ("number", Value::Integer(number)),
                    ("agent_id", text(agent_id)),
                    ("provider", text(provider)),
                    ("started_at", Value::Real(now())),
                ],
            )?;
            Ok(Some(attempt))
        })
    }

    /// False means the task was cancelled or taken over, and the caller must stop working on it.
    pub fn heartbeat(&self, task_id: &str, owner: &str, lease: f64) -> Result<bool, StoreError> {
        self.db.tx(|| -> Result<bool, StoreError> {
            let expires = now() + lease;
            let changed = self.db.execute(
                "UPDATE tasks SET lease_expires = ? WHERE id = ? AND lease_owner = ? AND state IN ('RUNNING', 'VALIDATING')",
                &[&expires, &task_id, &owner],
            )?;
            Ok(changed == 1)
        })
    }

    /// Close an attempt once; a late second result for the same attempt is ignored.
    pub fn end_attempt(
        &self,
        attempt_id: &str,
        outcome: Outcome,
        usage: Option<Usage>,
        detail: &str,
    ) -> Result<bool, StoreError> {
        let usage = usage.unwrap_or_default();
        self.db.tx(|| -> Result<bool, StoreError> {
            let at = now();
            let detail: String = detail.chars().take(4000).collect();
            let outcome = outcome.as_str();
            let changed = self.db.execute(
                "UPDATE attempts SET ended_at = ?, outcome = ?, detail = ?, requests = ?, input_tokens = ?, output_tokens = ? WHERE id = ? AND ended_at IS NULL",
                &[&at, &outcome, &detail, &usage.requests, &usage.input_tokens, &usage.output_tokens, &attempt_id],
            )?;
            Ok(changed == 1)
        })
    }

    pub fn record_validation(
        &self,
        task_id: &str,
        attempt_id: &str,
        report: &ValidationReport,
    ) -> Result<(), StoreError> {
        self.db.tx(|| -> Result<(), StoreError> {
            let report_json = serde_json::to_string(report).map_err(invalid)?;
            insert_row(
                &self.db,
                "validations",
                &[
                    ("id", text(new_id("v"))),
                    ("task_id", text(task_id)),
                    ("attempt_id", text(attempt_id)),
                    (
                        "passed",
                        Value::Integer(if report.passed { 1 } else { 0 }),
                    ),
                    ("fingerprint", text(&report.fingerprint)),
                    ("report", text(report_json)),
                    ("created_at", Value::Real(now())),
                ],
            )?;
            Ok(())
        })
    }

    pub fn last_validation(
        &self,
        task_id: &str,
    ) -> Result<Option<ValidationReport>, StoreError> {
        let report = self.db.value::<String>(
            "SELECT report FROM validations WHERE task_id = ? ORDER BY created_at DESC, id DESC LIMIT 1",
            &[&task_id],
        )?;
        match report {
            Some(report) if !report.is_empty() => parse_json(&report).map(Some),
            _ => Ok(None),
        }
    }

    /// How the agent signed that completed the task, if agents may be named in this job.
    pub fn signature(&self, task_id: &str) -> Result<Option<Author>, StoreError> {
        let row = self.db.one(
            "SELECT data FROM events WHERE kind = 'task.signed' AND task_id = ? ORDER BY seq DESC LIMIT 1",
            &[&task_id],
        )?;
        let Some(row) = row else {
            return Ok(None);
        };
        let data: String = row.get("data");
        let author: Author = parse_json(&data)?;
        Ok(Some(author))
    }

    /// The agent whose approval let the change of a task into the common result.
    pub fn reviewer(&self, task_id: &str) -> Result<Option<String>, StoreError> {
        let merged =
            "SELECT json_extract(data, '$.reviewer') FROM events WHERE kind = 'job.merged' AND task_id = ?";
        Ok(self.db.value::<String>(
            &format!("{merged} ORDER BY seq DESC LIMIT 1"),
            &[&task_id],
        )?)
    }

    pub fn set_commit(&self, task_id: &str, commit: Option<&str>) -> Result<(), StoreError> {
        self.db.tx(|| -> Result<(), StoreError> {
            let at = now();
            self.db.execute(
                "UPDATE tasks SET \"commit\" = ?, updated_at = ? WHERE id = ?",
                &[&commit, &at, &task_id],
            )?;
            Ok(())
        })
    }

    pub fn session(&self, agent_id: &str, task_id: &str) -> Result<Option<String>, StoreError> {
        Ok(self.db.value::<String>(
            "SELECT session_id FROM sessions WHERE agent_id = ? AND task_id = ?",
            &[&agent_id, &task_id],
        )?)
    }

    /// (task id, session id) of what the agent last worked on in a job.
    pub fn latest_session(
        &self,
        agent_id: &str,
        job_id: &str,
    ) -> Result<Option<(String, String)>, StoreError> {
        let row = self.db.one(
            "SELECT s.task_id, s.session_id FROM sessions s JOIN tasks t ON t.id = s.task_id WHERE s.agent_id = ? AND t.job_id = ? ORDER BY s.updated_at DESC LIMIT 1",
            &[&agent_id, &job_id],
        )?;
        Ok(row.map(|row| (row.get::<String>(0), row.get::<String>(1))))
    }

    /// Remember a session to continue, or forget it if it is not usable any more.
    pub fn save_session(
        &self,
        agent_id: &str,
        task_id: &str,
        provider: &str,
        session_id: Option<&str>,
    ) -> Result<(), StoreError> {
        self.db.tx(|| -> Result<(), StoreError> {
            self.db.execute(
                "DELETE FROM sessions WHERE agent_id = ? AND task_id = ?",
                &[&agent_id, &task_id],
            )?;
            if let Some(session_id) = session_id {
                if !session_id.is_empty() {
                    insert_row(
                        &self.db,
                        "sessions",
                        &[
                            ("agent_id", text(agent_id)),
                            ("task_id", text(task_id)),
                            ("provider", text(provider)),
                            ("session_id", text(session_id)),
                            ("updated_at", Value::Real(now())),
                        ],
                    )?;
                }
            }
            Ok(())
        })
    }

    /// Tasks that only a person can continue. Not those that a senior agent is looking at (`HELP`).
    pub fn for_person(&self, job_id: Option<&str>) -> Result<Vec<Task>, StoreError> {
        let helped: HashSet<String> = self
            .tasks(job_id, &[])?
            .into_iter()
            .filter(|task| HELP.contains(&task.contract.kind) && GOING.contains(&task.state))
            .filter_map(|task| task.parent_id)
            .collect();
        Ok(self
            .tasks(job_id, &[TaskState::NeedsHelp, TaskState::NeedsApproval])?
            .into_iter()
            .filter(|task| !helped.contains(&task.id))
            .collect())
    }

    pub fn children(&self, task_id: &str, kind: TaskKind) -> Result<Vec<Task>, StoreError> {
        let rows = self.db.all(
            "SELECT * FROM tasks WHERE parent_id = ? ORDER BY created_at, id",
            &[&task_id],
        )?;
        let mut children = Vec::new();
        for row in rows {
            let task = task_from_row(&row)?;
            if task.contract.kind == kind {
                children.push(task);
            }
        }
        Ok(children)
    }

    // -- recovery and time --------------------------------------------------------------------------

    /// Take back tasks whose lease expired or belongs to an orchestrator that no longer exists.
    ///
    /// Only the holder of the orchestrator lock may call this, so a foreign owner is always a dead one.
    /// A planned stop does not count as an interruption.
    pub fn recover(&self, owner: &str, planned: bool) -> Result<Vec<String>, StoreError> {
        let mut recovered = Vec::new();
        self.db.tx(|| -> Result<(), StoreError> {
            for task in self.tasks(None, &[TaskState::Running, TaskState::Validating])? {
                if task.lease_owner.as_deref() == Some(owner)
                    && task.lease_expires.unwrap_or(0.0) > now()
                {
                    continue;
                }
                let at = now();
                let interrupted = Outcome::Interrupted.as_str();
                self.db.execute(
                    "UPDATE attempts SET ended_at = ?, outcome = ? WHERE task_id = ? AND ended_at IS NULL",
                    &[&at, &interrupted, &task.id],
                )?;
                let count = task.interruptions + if planned { 0 } else { 1 };
                let state = if count > MAX_INTERRUPTIONS {
                    TaskState::NeedsHelp
                } else {
                    TaskState::Ready
                };
                self.transition(
                    &task.id,
                    state,
                    &format!("interrupted while {}", task.state),
                    TaskFields {
                        interruptions: Some(count),
                        ..Default::default()
                    },
                )?;
                recovered.push(task.id.clone());
            }
            Ok(())
        })?;
        Ok(recovered)
    }

    /// Apply everything that follows from time or from other tasks. Returns the tasks that changed.
    pub fn advance(&self) -> Result<Vec<String>, StoreError> {
        let mut changed = Vec::new();
        self.db.tx(|| -> Result<(), StoreError> {
            let at = now();
            for task in self.tasks(None, &[])? {
                if states::TERMINAL.contains(&task.state) {
                    continue;
                }
                if task
                    .contract
                    .deadline
                    .is_some_and(|deadline| deadline != 0.0 && deadline <= at)
                {
                    self.transition(
                        &task.id,
                        TaskState::Failed,
                        "deadline passed",
                        TaskFields::default(),
                    )?;
                } else if task.state == TaskState::WaitingDependency && !self.has_wait(&task.id)? {
                    if !self.dependency_step(&task)? {
                        continue;
                    }
                } else if task.state == TaskState::WaitingQuota && task.not_before <= at {
                    self.transition(
                        &task.id,
                        TaskState::Ready,
                        "quota or provider wait is over",
                        TaskFields::default(),
                    )?;
                } else if task.state == TaskState::WaitingMessage
                    || task.state == TaskState::WaitingDependency
                {
                    let Some(why) = self.wait_over(&task.id, at)? else {
                        continue;
                    };
                    self.transition(
                        &task.id,
                        TaskState::Ready,
                        &why,
                        TaskFields::default(),
                    )?;
                } else {
                    continue;
                }
                changed.push(task.id.clone());
            }
            Ok(())
        })?;
        Ok(changed)
    }

    fn dependency_step(&self, task: &Task) -> Result<bool, StoreError> {
        let deps = self.dependencies(&task.id)?;
        let broken: Vec<&Task> = deps
            .iter()
            .filter(|dep| {
                dep.state == TaskState::Failed || dep.state == TaskState::Cancelled
            })
            .collect();
        if let Some(first) = broken.first() {
            self.transition(
                &task.id,
                TaskState::Failed,
                &format!("dependency {} is {}", first.id, first.state),
                TaskFields::default(),
            )?;
        } else if deps
            .iter()
            .all(|dep| dep.state == TaskState::Completed)
        {
            self.transition(
                &task.id,
                TaskState::Ready,
                "dependencies completed",
                TaskFields::default(),
            )?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn has_wait(&self, task_id: &str) -> Result<bool, StoreError> {
        Ok(self
            .db
            .value::<i64>("SELECT 1 FROM waits WHERE task_id = ?", &[&task_id])?
            .is_some())
    }

    fn wait_over(&self, task_id: &str, at: f64) -> Result<Option<String>, StoreError> {
        let wait = self
            .db
            .one("SELECT * FROM waits WHERE task_id = ?", &[&task_id])?;
        let Some(wait) = wait else {
            return Ok(Some("nothing left to wait for".to_string()));
        };
        let on_task: Option<String> = wait.get("on_task");
        if let Some(on_task) = on_task.as_deref().filter(|value| !value.is_empty()) {
            let state = self.get(on_task)?.state;
            if states::TERMINAL.contains(&state) {
                return Ok(Some(format!("{on_task} is {state}")));
            }
        } else {
            let message_id: String = wait.get("message_id");
            let agent_id: String = wait.get("agent_id");
            if self
                .db
                .value::<i64>(
                    "SELECT 1 FROM messages WHERE reply_to = ? AND recipient = ?",
                    &[&message_id, &agent_id],
                )?
                .is_some()
            {
                return Ok(Some("answer received".to_string()));
            }
        }
        let expires_at: f64 = wait.get("expires_at");
        if expires_at <= at {
            Ok(Some("no answer in time".to_string()))
        } else {
            Ok(None)
        }
    }

    /// The next moment at which `advance` or `dispatchable` could change something by itself.
    pub fn next_event_at(&self) -> Result<Option<f64>, StoreError> {
        let at = now();
        let sql = "SELECT min(t) FROM (SELECT not_before AS t FROM tasks WHERE state IN ('READY', 'WAITING_QUOTA')"
            .to_string()
            + " UNION ALL SELECT expires_at FROM waits"
            + " UNION ALL SELECT next_look FROM pull_requests"
            + " UNION ALL SELECT json_extract(contract, '$.deadline') FROM tasks"
            + " WHERE state NOT IN ('COMPLETED', 'FAILED', 'CANCELLED')) WHERE t > ?";
        Ok(self.db.value::<f64>(&sql, &[&at])?)
    }

    fn has_open_pull(&self, job_id: &str) -> Result<bool, StoreError> {
        let state = self.db.value::<String>(
            "SELECT state FROM pull_requests WHERE job_id = ?",
            &[&job_id],
        )?;
        Ok(state.is_some_and(|state| {
            !matches!(state.as_str(), "person" | "merged" | "closed")
        }))
    }

    /// Close jobs in which nothing can happen any more. A pull request that a person has to decide about is over
    /// for its job.
    pub fn finish_jobs(&self) -> Result<Vec<String>, StoreError> {
        let mut done = Vec::new();
        self.db.tx(|| -> Result<(), StoreError> {
            for job in self.jobs()? {
                let open = self
                    .tasks(Some(&job.id), &[])?
                    .into_iter()
                    .any(|task| !states::TERMINAL.contains(&task.state));
                if job.state == JobState::Active && !open && !self.has_open_pull(&job.id)? {
                    self.set_job_state(&job.id, JobState::Finished)?;
                    done.push(job.id.clone());
                }
            }
            Ok(())
        })?;
        Ok(done)
    }
}

pub fn job_from(
    project: &str,
    objective: &str,
    repo: &str,
    data_policy: DataPolicy,
    fhnw_eligible: bool,
    github: bool,
    copilot: bool,
    mode: &str,
) -> Job {
    Job {
        id: new_id("j"),
        project: project.to_string(),
        objective: objective.to_string(),
        mode: mode.to_string(),
        source_repo: repo.to_string(),
        base_commit: String::new(),
        data_policy,
        fhnw_eligible,
        github,
        copilot,
        tools: Vec::new(),
        state: JobState::Active,
        deadline: None,
        created_at: now(),
    }
}

// Private copies of the two helpers from security/protected.py that the store needs. The module
// is still empty; they are kept here until it is ported.

const TEST_TOOLING: &[&str] = &[
    "**/conftest.py",
    "**/pytest.ini",
    "**/tox.ini",
    "**/noxfile.py",
    "**/setup.cfg",
    "**/pyproject.toml",
    "**/sitecustomize.py",
    "**/usercustomize.py",
    "**/*.pth",
    "**/Makefile",
    "**/justfile",
    "**/package.json",
    "**/jest.config.*",
    "**/vitest.config.*",
    "**/build.rs",
    "**/.cargo/**",
    "**/build.gradle*",
    "**/pom.xml",
];

const REMOVED: &str = "[key removed]";

static KEY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        concat!(
            "-----BEGIN [A-Z ]*PRIVATE KEY-----",
            "|\\bgh[pousr]_[A-Za-z0-9]{36,}",
            "|\\bgithub_pat_[A-Za-z0-9_]{40,}",
            "|\\bglpat-[\\w-]{20,}",
            "|\\bsk-[A-Za-z0-9_-]{32,}",
            "|\\bAKIA[0-9A-Z]{16}\\b",
            "|\\bAIza[\\w-]{35,}",
            "|\\bxox[abprs]-[\\w-]{20,}",
        ),
    )
    .expect("key pattern")
});

static BLOCK_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        concat!(
            "(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----",
            "(?:.*?-----END [A-Z ]*PRIVATE KEY-----|\\S*(?:\\s+\\S{20,})*)",
        ),
    )
    .expect("key block pattern")
});

static KEY_LINE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^[ \t+\-|>]{0,8}[A-Za-z0-9+/]{60,}={0,2}[ \t\r"',\\]{0,4}$"#)
        .expect("key line pattern")
});

fn has_magic(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

fn glob_regex(pattern: &str) -> Regex {
    let mut pattern = pattern.to_lowercase();
    if pattern.ends_with('/') {
        pattern.push_str("**");
    }
    let parts: Vec<&str> = pattern.split('/').collect();
    let mut out = String::from("(?s)^");
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        let previous_globstar = index > 0 && parts[index - 1] == "**";
        if index > 0 && !previous_globstar {
            out.push('/');
        }
        if *part == "**" {
            if last {
                out.push_str(".*");
            } else {
                out.push_str("(?:.*/)?");
            }
        } else {
            let chars: Vec<char> = part.chars().collect();
            let mut at = 0;
            while at < chars.len() {
                match chars[at] {
                    '*' => {
                        out.push_str("[^/]*");
                        at += 1;
                    }
                    '?' => {
                        out.push_str("[^/]");
                        at += 1;
                    }
                    '[' => {
                        let mut end = at + 1;
                        while end < chars.len() && chars[end] != ']' {
                            end += 1;
                        }
                        if end == chars.len() {
                            out.push_str("\\[");
                            at += 1;
                        } else {
                            out.push('[');
                            let mut start = at + 1;
                            if start < end && chars[start] == '!' {
                                out.push('^');
                                start += 1;
                            }
                            for ch in &chars[start..end] {
                                if *ch == '\\' || *ch == '[' {
                                    out.push('\\');
                                }
                                out.push(*ch);
                            }
                            out.push(']');
                            at = end + 1;
                        }
                    }
                    '\\' => {
                        if at + 1 < chars.len() {
                            at += 1;
                            out.push_str(&regex::escape(&chars[at].to_string()));
                            at += 1;
                        } else {
                            out.push_str("\\\\");
                            at += 1;
                        }
                    }
                    other => {
                        out.push_str(&regex::escape(&other.to_string()));
                        at += 1;
                    }
                }
            }
        }
    }
    out.push('$');
    Regex::new(&out).expect("glob pattern")
}

fn matches_pattern(path: &str, pattern: &str) -> bool {
    glob_regex(pattern).is_match(&path.to_lowercase())
}

fn matches_any(path: &str, patterns: &[&str]) -> bool {
    patterns
        .iter()
        .any(|pattern| matches_pattern(path, pattern))
}

fn allowed(path: &str, patterns: &[String]) -> bool {
    patterns
        .iter()
        .any(|pattern| matches_pattern(path, pattern))
}

fn is_narrower(pattern: &str, parents: &[String]) -> bool {
    if parents.iter().any(|parent| parent == pattern) {
        return true;
    }
    if matches_any(pattern, TEST_TOOLING) {
        return false;
    }
    if parents.iter().any(|parent| parent == "**") {
        return true;
    }
    if !has_magic(pattern) {
        return allowed(pattern, parents);
    }
    let magic = pattern
        .find(['*', '?', '['])
        .expect("pattern has magic");
    let fixed = &pattern[..magic];
    parents.iter().any(|parent| {
        parent.ends_with("/**")
            && !has_magic(&parent[..parent.len() - 3])
            && fixed.starts_with(&parent[..parent.len() - 2])
    })
}

fn is_key_line(line: &str) -> bool {
    if !KEY_LINE_PATTERN.is_match(line) {
        return false;
    }
    let has_lower = line.chars().any(|ch| ch.is_ascii_lowercase());
    let has_upper = line.chars().any(|ch| ch.is_ascii_uppercase());
    let has_digit = line.chars().any(|ch| ch.is_ascii_digit());
    has_lower && has_upper && has_digit
}

fn replace_key_lines(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < lines.len() {
        if is_key_line(lines[index]) {
            while index < lines.len() && is_key_line(lines[index]) {
                index += 1;
            }
            out.push_str(REMOVED);
            if index < lines.len() {
                out.push('\n');
            }
        } else {
            out.push_str(lines[index]);
            index += 1;
            if index < lines.len() {
                out.push('\n');
            }
        }
    }
    out
}

fn redact_once(text: &str) -> String {
    let blocked = BLOCK_PATTERN.replace_all(text, REMOVED);
    let keys = KEY_PATTERN.replace_all(&blocked, REMOVED);
    replace_key_lines(&keys)
}

/// Without keys. Has to come before a text is cut, because nobody recognises half a key.
fn redact(text: &str) -> String {
    let redacted = redact_once(text);
    if redacted.contains('\0') {
        redact_once(&redacted.replace('\0', ""))
    } else {
        redacted
    }
}
