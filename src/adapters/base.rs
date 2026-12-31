//! Python module: `adapters/base.py`.
//!
//! What the orchestrator needs from a provider: run one bounded turn and say honestly how it ended.

use std::path::PathBuf;
use std::rc::Rc;

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::models::{AgentDef, Gauge, Job, Task, TurnResult, Usage};

#[derive(Clone)]
pub struct Turn {
    pub attempt_id: String,
    pub job: Job,
    pub task: Task,
    pub agent: AgentDef,
    pub prompt: String,
    pub workspace: PathBuf,
    pub writable: bool,
    pub git_dir: PathBuf,
    /// private to this agent and task, kept between turns
    pub home: PathBuf,
    /// private to this attempt, removed afterwards
    pub run_dir: PathBuf,
    pub log: PathBuf,
    pub timeout: f64,
    /// a session of the same agent and task that can be continued
    pub session_id: Option<String>,
    pub office_socket: Option<PathBuf>,
    /// the form of the answer, for agents that are consulted in writing
    pub schema: Option<Value>,
    /// by earlier attempts of the task
    pub used: Usage,
    /// why the provider must not be asked again, before every call
    pub objection: Rc<dyn Fn() -> Option<String>>,
    pub cancel: CancellationToken,
}

impl Turn {
    /// The default objection: nothing stops the provider from being asked.
    pub fn no_objection() -> Rc<dyn Fn() -> Option<String>> {
        Rc::new(|| None)
    }
}

#[async_trait(?Send)]
pub trait Adapter {
    /// Its agents have no tools: they answer in writing, and only in the form they are asked for.
    fn written(&self) -> bool;

    /// Run the turn. Expected failures are outcomes; only bugs raise. Cancellation ends all processes.
    async fn run(&self, turn: Turn) -> TurnResult;

    /// Reasons why this adapter cannot work now. Never runs inference.
    async fn problems(&self) -> Vec<String>;

    /// How many turns may run at the same time now.
    fn capacity(&self) -> usize;

    /// Live numbers for people, if this adapter sees the single requests.
    fn gauge(&self) -> Option<Gauge>;

    async fn aclose(&self);
}
