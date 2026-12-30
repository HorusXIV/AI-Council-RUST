//! Python module: `web/model.py`.
//!
//! What the web page is told. The page shows this and computes nothing about the office itself.

use serde::{Deserialize, Serialize};

use crate::config::OrderedMap;
use crate::models::{JobState, MessageType, Outcome, Role, TaskKind, TaskState};
use crate::security::policy::Reach;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfficeView {
    /// "open", "paused", "stopped" (kill switch) or "closed" (no orchestrator is running)
    pub state: String,
    /// why this computer starts nothing new at the moment
    #[serde(default)]
    pub pressure: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobView {
    pub id: String,
    pub project: String,
    pub objective: String,
    pub state: JobState,
    pub created_at: f64,
    pub deadline: Option<f64>,
    /// COMPLETED tasks, without reviews and replies
    pub done: i64,
    /// all tasks except CANCELLED ones, without reviews and replies
    pub total: i64,
    pub branch: String,
}

/// The pull request of a job on GitHub.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullView {
    pub job_id: String,
    /// None until it is opened
    pub number: Option<i64>,
    /// empty until it is opened
    pub url: String,
    pub title: String,
    /// only a person can go on, on GitHub
    pub needs_person: bool,
    /// merged or closed
    pub over: bool,
    /// such as "waits for Copilot", to be shown after its name
    pub doing: String,
    /// why, may be empty
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskView {
    pub id: String,
    pub job_id: String,
    pub parent_id: Option<String>,
    pub depth: i64,
    pub kind: TaskKind,
    pub role: Role,
    /// first line of the objective
    pub title: String,
    pub state: TaskState,
    pub reason: String,
    pub agent_id: Option<String>,
    pub attempts: i64,
    pub max_attempts: i64,
    pub depends_on: Vec<String>,
    pub created_at: f64,
    pub updated_at: f64,
    /// a senior agent is looking at it, so it does not need a person now
    #[serde(default)]
    pub helped: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerView {
    pub id: String,
    pub role: Role,
    pub provider: String,
    pub model: String,
    /// hired only for the current load
    pub extra: bool,
    /// the task it works on now
    #[serde(default)]
    pub task_id: Option<String>,
    /// start of the current attempt
    #[serde(default)]
    pub since: Option<f64>,
    /// answers and tokens of the current attempt so far
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub tokens: i64,
    /// ended attempts in the last 24 hours
    #[serde(default)]
    pub turns: i64,
    #[serde(default)]
    pub unread: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderView {
    pub name: String,
    pub reach: Reach,
    /// "available", "paused" or "waiting"
    pub state: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub next_try: Option<f64>,
    /// False: `next_try` is a guess
    #[serde(default)]
    pub reset_known: bool,
    /// requests that may run at the same time; None if this provider is not measured
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub in_flight: i64,
    #[serde(default)]
    pub waiting: i64,
    /// tokens per second of a single answer, now
    #[serde(default)]
    pub speed: Option<f64>,
    /// the same with little load
    #[serde(default)]
    pub normal_speed: Option<f64>,
    #[serde(default)]
    pub requests_24h: i64,
    /// of a subscription, such as "5 hours: 60% left"
    #[serde(default)]
    pub left: Vec<String>,
    #[serde(default)]
    pub tokens_24h: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeedPoint {
    /// start of the interval
    pub at: f64,
    /// median tokens per second of the answers in it; None if none was long enough
    pub speed: Option<f64>,
    /// most requests at the same time
    pub in_flight: i64,
    pub answers: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageView {
    pub id: String,
    pub at: f64,
    pub job_id: String,
    pub task_id: String,
    pub sender: String,
    pub recipient: String,
    #[serde(rename = "type")]
    pub r#type: MessageType,
    pub body: String,
    pub reply_to: Option<String>,
    pub read: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventView {
    pub seq: i64,
    pub at: f64,
    pub text: String,
    /// "info", "good" or "bad"
    pub level: String,
    pub job_id: Option<String>,
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub now: f64,
    pub office: OfficeView,
    pub jobs: Vec<JobView>,
    pub tasks: Vec<TaskView>,
    pub workers: Vec<WorkerView>,
    pub providers: Vec<ProviderView>,
    /// by provider
    pub speed: OrderedMap<Vec<SpeedPoint>>,
    pub messages: Vec<MessageView>,
    pub events: Vec<EventView>,
    /// of these jobs
    #[serde(default)]
    pub pulls: Vec<PullView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptView {
    pub id: String,
    pub number: i64,
    pub agent_id: String,
    pub started_at: f64,
    pub ended_at: Option<f64>,
    pub outcome: Option<Outcome>,
    pub detail: String,
    pub requests: i64,
    pub tokens: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskDetail {
    pub task: TaskView,
    pub specification: String,
    pub permitted_paths: Vec<String>,
    pub checks: Vec<String>,
    pub acceptance_criteria: Vec<String>,
    pub risk: String,
    pub data_policy: String,
    pub attempts: Vec<AttemptView>,
    /// `summary()` of the last validation; None if there was none
    pub validation: Option<String>,
    pub validation_passed: Option<bool>,
    /// what the agent said at the end of its last successful attempt
    pub result: String,
    /// the last validated change as a unified diff
    pub patch: String,
    pub messages: Vec<MessageView>,
}
