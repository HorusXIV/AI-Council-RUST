//! Python module: `metrics.py`.
//!
//! What a job took and how well it went, counted from the database. Nothing here is estimated: what was not recorded is
//! None or 0, and the names say what is counted.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{OrderedMap, Settings};
use crate::db::{Database, DbError, Row};
use crate::models::JobState;
use crate::security::policy::Reach;
use crate::validation::review::parse_verdict;

pub const CHANGE_KINDS: &[&str] = &["implement", "test", "document"];

/// Of one provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Use {
    #[serde(default)]
    pub turns: i64,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobMetrics {
    pub job_id: String,
    pub objective: String,
    pub state: JobState,
    pub seconds: f64,
    pub changes: i64,
    pub completed: i64,
    pub checked: i64,
    pub passed_first: i64,
    pub repairs: i64,
    pub advice: i64,
    pub asked_person: i64,
    pub messages: i64,
    pub reviews: i64,
    pub changes_asked: i64,
    #[serde(rename = "use")]
    pub used: OrderedMap<Use>,
    pub premium_turns: i64,
}

impl JobMetrics {
    /// The part of the checked changes that was right at once.
    pub fn first_pass(&self) -> Option<f64> {
        if self.checked != 0 {
            Some(self.passed_first as f64 / self.checked as f64)
        } else {
            None
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MetricsError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
}

/// KeyError if there is no such job.
///
/// - The end of a job is the last `job.state` event with the state FINISHED or CANCELLED, if that is its state now.
/// - `asked_person` counts `task.state` events whose data has "new" NEEDS_HELP or NEEDS_APPROVAL.
/// - The verdict of a review is `parse_verdict(task.reason)` (validation/review.py). A completed review without a
///   readable verdict counts in `reviews` only.
/// - A provider that is not configured any more is not external.
/// - Reads with a few queries for the whole job, not with one per task.
pub fn job_metrics(
    db: &Database,
    settings: &Settings,
    job_id: &str,
    at: f64,
) -> Result<JobMetrics, MetricsError> {
    let job = db
        .one(
            "SELECT id, objective, state, created_at FROM jobs WHERE id = ?",
            &[&job_id],
        )?
        .ok_or_else(|| MetricsError::NotFound(format!("no such job: {job_id}")))?;
    let state = JobState::from_str(&job.get::<String>("state"))
        .map_err(|error| MetricsError::Invalid(format!("{error}")))?;
    let end = end(db, job_id, state)?;
    let tasks = db.all(
        "SELECT id, contract, state, reason FROM tasks WHERE job_id = ?",
        &[&job_id],
    )?;
    let mut change_tasks: Vec<&Row> = Vec::new();
    let mut reviews: Vec<&Row> = Vec::new();
    for task in &tasks {
        let task_kind = kind(&task.get::<String>("contract"))?;
        if CHANGE_KINDS.contains(&task_kind.as_str()) {
            change_tasks.push(task);
        }
        if task_kind == "review" && task.get::<String>("state") == "COMPLETED" {
            reviews.push(task);
        }
    }
    let changes: HashSet<String> = change_tasks
        .iter()
        .map(|task| task.get::<String>("id"))
        .collect();
    let (checked, passed_first, repairs) = validations(db, job_id, &changes)?;
    let used = use_by_provider(db, job_id)?;
    let external: HashSet<String> = settings
        .providers
        .iter()
        .filter(|(_, provider)| provider.reach == Reach::External)
        .map(|(name, _)| name.clone())
        .collect();
    let created_at: f64 = job.get("created_at");
    let seconds = (end.unwrap_or(at)) - created_at;
    let completed = change_tasks
        .iter()
        .filter(|task| task.get::<String>("state") == "COMPLETED")
        .count() as i64;
    let changes_asked = reviews
        .iter()
        .filter(|task| verdict_not_approved(&task.get::<String>("reason")))
        .count() as i64;
    let premium_turns = used
        .iter()
        .filter(|(name, _)| external.contains(*name))
        .map(|(_, usage)| usage.turns)
        .sum();
    Ok(JobMetrics {
        job_id: job.get("id"),
        objective: job.get("objective"),
        state,
        seconds,
        changes: change_tasks.len() as i64,
        completed,
        checked,
        passed_first,
        repairs,
        advice: db
            .value::<i64>(
                "SELECT count(*) FROM events WHERE job_id = ? AND kind = 'task.advice'",
                &[&job_id],
            )?
            .unwrap_or(0),
        asked_person: asked_person(db, job_id)?,
        messages: db
            .value::<i64>(
                "SELECT count(*) FROM messages WHERE job_id = ? AND sender != 'human' AND recipient != 'human'",
                &[&job_id],
            )?
            .unwrap_or(0),
        reviews: reviews.len() as i64,
        changes_asked,
        used,
        premium_turns,
    })
}

fn kind(contract: &str) -> Result<String, MetricsError> {
    let value: Value =
        serde_json::from_str(contract).map_err(|error| MetricsError::Invalid(error.to_string()))?;
    Ok(match value.get("kind") {
        Some(Value::String(kind)) => kind.clone(),
        Some(other) => python_str(other),
        None => "implement".to_string(),
    })
}

fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn end(db: &Database, job_id: &str, state: JobState) -> Result<Option<f64>, DbError> {
    if !matches!(state, JobState::Finished | JobState::Cancelled) {
        return Ok(None);
    }
    db.value::<f64>(
        "SELECT max(at) FROM events WHERE job_id = ? AND kind = 'job.state' AND json_extract(data, '$.state') = ?",
        &[&job_id, &state.as_str()],
    )
}

fn verdict_not_approved(reason: &str) -> bool {
    parse_verdict(reason).is_some_and(|verdict| !verdict.approved())
}

fn asked_person(db: &Database, job_id: &str) -> Result<i64, DbError> {
    Ok(db
        .value::<i64>(
            "SELECT count(*) FROM events WHERE job_id = ? AND kind = 'task.state' AND json_extract(data, '$.new') IN ('NEEDS_HELP', 'NEEDS_APPROVAL')",
            &[&job_id],
        )?
        .unwrap_or(0))
}

fn validations(
    db: &Database,
    job_id: &str,
    changes: &HashSet<String>,
) -> Result<(i64, i64, i64), DbError> {
    let rows = db.all(
        "SELECT v.task_id, v.passed FROM validations v JOIN tasks t ON t.id = v.task_id WHERE t.job_id = ? ORDER BY v.created_at, v.id",
        &[&job_id],
    )?;
    let rows: Vec<Row> = rows
        .into_iter()
        .filter(|row| changes.contains(&row.get::<String>("task_id")))
        .collect();
    let mut first: HashMap<String, bool> = HashMap::new();
    for row in &rows {
        let task_id: String = row.get("task_id");
        let passed = row.get::<i64>("passed") != 0;
        first.entry(task_id).or_insert(passed);
    }
    Ok((
        first.len() as i64,
        first.values().filter(|passed| **passed).count() as i64,
        (rows.len() - first.len()) as i64,
    ))
}

fn use_by_provider(db: &Database, job_id: &str) -> Result<OrderedMap<Use>, DbError> {
    let rows = db.all(
        "SELECT a.provider, count(*) AS turns, sum(a.requests) AS requests, sum(a.input_tokens) AS input_tokens, sum(a.output_tokens) AS output_tokens FROM attempts a JOIN tasks t ON t.id = a.task_id WHERE t.job_id = ? GROUP BY a.provider",
        &[&job_id],
    )?;
    let mut used = OrderedMap::new();
    for row in rows {
        used.insert(
            row.get("provider"),
            Use {
                turns: row.get("turns"),
                requests: row.get("requests"),
                input_tokens: row.get("input_tokens"),
                output_tokens: row.get("output_tokens"),
            },
        );
    }
    Ok(used)
}

/// What all providers together did for these jobs.
pub fn total(jobs: &[JobMetrics]) -> Use {
    let mut out = Use::default();
    for job in jobs {
        for used in job.used.values() {
            out.turns += used.turns;
            out.requests += used.requests;
            out.input_tokens += used.input_tokens;
            out.output_tokens += used.output_tokens;
        }
    }
    out
}
