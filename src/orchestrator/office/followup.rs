//! Python module: `orchestrator/office.py`, the follow-up of turns.
//!
//! Which file owns which method of the Python class `Orchestrator` is listed in `mod.rs`.

use std::collections::HashMap;
use std::ffi::CStr;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::compat;
use crate::conventions;
use crate::db::EventAt;
use crate::mailbox::mailbox::{MAX_BODY, ORCHESTRATOR, SendOptions};
use crate::models::{
    now, AgentDef, CommandResult, DataPolicy, Job, Level, Message, MessageType, Outcome,
    ReviewNeed, Role, Task, TaskContract, TaskKind, TaskState as S, TurnResult, ValidationCommand,
    ValidationReport,
};
use crate::orchestrator::forms::{self, FormError};
use crate::orchestrator::prompts::{self, Incomplete};
use crate::orchestrator::states;
use crate::orchestrator::store::{MAX_REASON, TaskFields};
use crate::security::writing::{self, ApplyError};
use crate::validation::review::{parse_verdict, required_review};
use crate::workspace::WorkspaceError;

use super::{
    ADVISERS, MISTAKE, OfficeError, Orchestrator, RESCUED, STUCK, WITHOUT_MEMORY,
};
use crate::models::INTERNAL;

fn first_line_prefix(text: &str, limit: usize) -> String {
    let line = compat::splitlines(text).into_iter().next().unwrap_or("");
    line.chars().take(limit).collect()
}

fn option_text(value: Option<&String>) -> &str {
    value.map(String::as_str).unwrap_or("")
}

fn os_strerror(error: &std::io::Error) -> String {
    let Some(code) = error.raw_os_error() else {
        return error.to_string();
    };
    // SAFETY: `strerror` returns a pointer to a static NUL-terminated message for a known error code.
    let message = unsafe { nix::libc::strerror(code) };
    if message.is_null() {
        error.to_string()
    } else {
        unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    }
}

struct ApprovalStep {
    job: Job,
    review: Option<Task>,
}

enum ReviewStep {
    Apply(Task),
    MergeAnyway(String),
    WithoutReview {
        need: ReviewNeed,
        why: String,
        key: String,
    },
}

impl Orchestrator {
    /// Continue tasks whose review ended or on which a person decided.
    pub fn follow_up(self: &Rc<Self>) -> Result<(), OfficeError> {
        for task in self
            .store
            .tasks(None, &[S::Reviewing, S::NeedsApproval, S::NeedsHelp])?
        {
            if self.following.borrow().contains_key(&task.id) {
                continue;
            }
            if task.state == S::NeedsHelp {
                self.help(&task)?;
                continue;
            }
            let office = Rc::clone(self);
            if task.state == S::NeedsApproval {
                let Some(step) = self.approval_step(&task)? else {
                    continue;
                };
                let task_id = task.id.clone();
                let handle = tokio::task::spawn_local(async move {
                    let outcome = office
                        .guard(
                            &task_id,
                            office.merge(&step.job, &task_id, step.review.as_ref()),
                        )
                        .await;
                    if let Err(error) = outcome {
                        log::error!("following up on {task_id}: {error}");
                    }
                });
                self.following.borrow_mut().insert(task.id, handle);
                continue;
            }
            let Some(review) = self
                .store
                .children(&task.id, TaskKind::Review)?
                .last()
                .cloned()
            else {
                continue;
            };
            let Some(step) = self.review_step(&task, &review)? else {
                continue;
            };
            let task_id = task.id.clone();
            let inserted = task.id.clone();
            let handle = tokio::task::spawn_local(async move {
                let outcome = office
                    .guard(&task_id, office.run_review_step(&task, step))
                    .await;
                if let Err(error) = outcome {
                    log::error!("following up on {task_id}: {error}");
                }
            });
            self.following.borrow_mut().insert(inserted, handle);
        }
        self.store.finish_jobs()?;
        Ok(())
    }

    /// Open a writing turn's worktree and bring in finished work before the author continues.
    pub async fn update_from_integration(
        &self,
        job: &Job,
        task: &Task,
        agent_id: &str,
    ) -> Result<(PathBuf, String), OfficeError> {
        let ws = &self.workspaces;
        let known = ws.tree(&job.id, &task.id).exists();
        let path = ws.open(&job.id, &task.id).await?;
        if !known || ws.is_current(&job.id, &task.id).await? {
            return Ok((path, String::new()));
        }
        let author = self.author(job, Some(agent_id));
        let (_, _, violations, _) = ws
            .capture(
                &job.id,
                &task.id,
                &task.contract,
                |_| "chore: save work in progress".to_string(),
                author.as_ref(),
            )
            .await?;
        if !violations.is_empty() {
            // Validation reports these. Refreshing now could overwrite unsaved work.
            return Ok((path, String::new()));
        }
        let conflicts = match ws.refresh(&job.id, &task.id, author.as_ref()).await {
            Ok(conflicts) => conflicts,
            Err(WorkspaceError::InTheWay(error)) => {
                return Ok((
                    path,
                    format!("What colleagues finished is missing here. Move or delete what is in its way: {error}"),
                ));
            }
            Err(error) => return Err(error.into()),
        };
        let notes = if !conflicts.is_empty() {
            format!(
                "Colleagues changed the same lines. Resolve the conflict markers in: {}",
                conflicts.join(", ")
            )
        } else if ws.is_current(&job.id, &task.id).await? {
            "The files now also contain what colleagues finished in the meantime.".to_string()
        } else {
            String::new()
        };
        Ok((path, notes))
    }

    /// The next step for a task that its agent cannot finish: advice of a senior agent (`finish_advice`), then
    /// senior agents that write the change themselves (`finish_rescue`). If none may see the task, or it changes no
    /// files, a colleague starts over instead; an objective for which nobody finds a plan is then done as one task.
    /// How much of that happens is up to the mode; after that, only a person can continue. Everything that does not
    /// depend on the task goes on meanwhile.
    pub fn help(&self, task: &Task) -> Result<(), OfficeError> {
        let c = &task.contract;
        let mode = self.mode(&task.job_id)?;
        let stuck = STUCK.iter().any(|prefix| task.reason.starts_with(prefix));
        if task.agent_id.as_deref().is_none_or(|agent| agent.is_empty())
            || INTERNAL.contains(&c.kind)
            || !(stuck || task.reason.starts_with(MISTAKE))
        {
            return Ok(());
        }
        let advice = self.store.children(&task.id, TaskKind::Advice)?;
        let rescues = self.store.children(&task.id, TaskKind::Rescue)?;
        if advice
            .iter()
            .chain(rescues.iter())
            .any(|child| child.state != S::NeedsHelp && !states::TERMINAL.contains(&child.state))
        {
            return Ok(());
        }
        let mut kind: Option<TaskKind> = None;
        if c.writes() && stuck && !self.advisers(task)?.is_empty() {
            if mode.advice && advice.is_empty() {
                kind = Some(TaskKind::Advice);
            } else if (rescues.len() as i64) < mode.rescues {
                kind = Some(TaskKind::Rescue);
            }
        } else if self.restarts(task)? < mode.restarts {
            let mut old = advice.clone();
            old.extend(rescues.clone());
            self.drop_tasks(&old)?;
            let mut said = "a colleague starts over".to_string();
            self.db.tx(|| -> Result<(), OfficeError> {
                if c.kind == TaskKind::Plan && self.restarts(task)? > 0 {
                    said = "there is no plan, so it is done as one task".to_string();
                    let mut amended = c.clone();
                    amended.kind = TaskKind::Implement;
                    amended.role = Role::JuniorDeveloper;
                    self.store.amend(&task.id, &amended)?;
                }
                self.note(
                    "task.restarted",
                    task,
                    &format!("{}; {said}", task.reason),
                    None,
                )?;
                self.store.start_over(
                    &task.id,
                    &format!("another agent got stuck: {}", task.reason),
                    TaskFields {
                        agent_id: Some(None),
                        ..Default::default()
                    },
                )?;
                Ok(())
            })?;
            return Ok(());
        }
        let Some(kind) = kind else {
            return Ok(());
        };
        let mut old = advice.clone();
        old.extend(rescues.clone());
        self.drop_tasks(&old)?;
        let (title, step) = match kind {
            TaskKind::Advice => ("Advice", "advice".to_string()),
            TaskKind::Rescue => (
                "Take over",
                format!("rescue-{}", rescues.len() + 1),
            ),
            _ => unreachable!("help only creates advice or rescue"),
        };
        let contract = TaskContract {
            objective: format!("{title}: {}", first_line_prefix(&c.objective, 200)),
            specification: String::new(),
            kind,
            change: None,
            role: ADVISERS[0],
            agent: None,
            permitted_paths: vec!["**".to_string()],
            acceptance_paths: Vec::new(),
            validation: Vec::new(),
            acceptance_criteria: Vec::new(),
            required_artifacts: Vec::new(),
            complexity: Level::Low,
            risk: Level::Low,
            data_policy: c.data_policy,
            deadline: c.deadline,
            budget: crate::models::Budget {
                max_attempts: 2,
                ..c.budget.clone()
            },
        };
        self.store.internal(
            &task.id,
            &contract,
            &format!("{step}:{}", task.id),
            None,
        )?;
        Ok(())
    }

    pub fn finish_plan(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        result: &TurnResult,
    ) -> Result<(), OfficeError> {
        let plan = match forms::read_plan(result, &task.contract) {
            Ok(plan) => plan,
            Err(error) => {
                self.retry(&task.id, &error.to_string(), false)?;
                return Ok(());
            }
        };
        self.db.tx(|| -> Result<(), OfficeError> {
            for (title, reason) in &plan.decisions {
                self.decisions.record(
                    &job.id,
                    &agent.id,
                    title,
                    reason,
                    Some(&task.id),
                    DataPolicy::Unset,
                    None,
                )?;
            }
            self.store.submit(&job.id, &plan.graph)?;
            self.complete(&task.id, &plan.summary, None)?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn finish_reply(
        &self,
        task: &Task,
        agent: &AgentDef,
        result: &TurnResult,
        messages: &[Message],
    ) -> Result<(), OfficeError> {
        let mut silent = Vec::new();
        for message in messages {
            if !self.mailbox.answered(&agent.id, &message.id)? {
                silent.push(message);
            }
        }
        if !silent.is_empty() && result.text.is_empty() {
            self.retry(&task.id, "the messages were not answered", false)?;
            return Ok(());
        }
        for message in silent {
            let recipient = if message.sender == ORCHESTRATOR {
                "human".to_string()
            } else {
                message.sender.clone()
            };
            self.mailbox.send(SendOptions {
                task_id: message.task_id.clone(),
                sender: agent.id.clone(),
                recipient,
                r#type: MessageType::Answer,
                body: prompts::shorten(&result.text, MAX_BODY),
                reply_to: Some(message.id.clone()),
                dedupe_key: Some(format!("answer:{}", message.id)),
                ..Default::default()
            })?;
        }
        self.complete(&task.id, "", None)?;
        Ok(())
    }

    pub fn finish_advice(
        &self,
        asked: &Task,
        adviser: &AgentDef,
        result: &TurnResult,
    ) -> Result<(), OfficeError> {
        let found = match forms::read_advice(result) {
            Ok(found) => found,
            Err(error) => {
                self.retry(&asked.id, &error.to_string(), false)?;
                return Ok(());
            }
        };
        self.db.tx(|| -> Result<(), OfficeError> {
            self.complete(&asked.id, "", None)?;
            let task = self.store.get(asked.parent_id.as_deref().unwrap_or(""))?;
            if task.state != S::NeedsHelp
                || task.agent_id.as_deref().is_none_or(|agent| agent.is_empty())
            {
                return Ok(());
            }
            self.mailbox.send(SendOptions {
                task_id: task.id.clone(),
                sender: ORCHESTRATOR.to_string(),
                recipient: task.agent_id.clone().unwrap_or_default(),
                r#type: MessageType::Finding,
                body: prompts::shorten(
                    &format!("{} looked at your task:\n{}", adviser.id, found.advice),
                    MAX_BODY,
                ),
                dedupe_key: Some(format!("advice:{}", asked.id)),
                ..Default::default()
            })?;
            self.db.event(
                "task.advice",
                EventAt {
                    job: Some(task.job_id.clone()),
                    task: Some(task.id.clone()),
                    agent: Some(adviser.id.clone()),
                },
                json!({}),
            )?;
            if !found.needs_person {
                self.store
                    .start_over(&task.id, "a senior agent gave advice", TaskFields::default())?;
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn finish_rescue(
        &self,
        asked: &Task,
        senior: &AgentDef,
        result: &TurnResult,
    ) -> Result<(), OfficeError> {
        let task = self.store.get(asked.parent_id.as_deref().unwrap_or(""))?;
        if task.state != S::NeedsHelp
            || task.agent_id.as_deref().is_none_or(|agent| agent.is_empty())
        {
            self.complete(&asked.id, "a person has decided in the meantime", None)?;
            return Ok(());
        }
        let c = task.contract.clone();
        let fixed = self.fixed(&task)?;
        let found = match forms::read_rescue(result, &c, &fixed) {
            Ok(found) => found,
            Err(error) => {
                self.retry(&asked.id, &error.to_string(), false)?;
                return Ok(());
            }
        };
        let files: Vec<(String, Option<String>)> = found
            .files
            .iter()
            .map(|file| (file.path.clone(), file.content.clone()))
            .collect();
        let edits: Vec<(String, String, String)> = found
            .edits
            .iter()
            .map(|edit| (edit.path.clone(), edit.old.clone(), edit.new.clone()))
            .collect();
        let tree = self.workspaces.tree(&task.job_id, &task.id);
        match writing::apply(&tree, files, edits) {
            Ok(()) => {}
            Err(ApplyError::NotApplied(error)) => {
                self.retry(&asked.id, &error.to_string(), false)?;
                return Ok(());
            }
            Err(ApplyError::Io(error)) => {
                self.retry(
                    &asked.id,
                    &format!("a file could not be written: {}", os_strerror(&error)),
                    false,
                )?;
                return Ok(());
            }
        }
        let mut about = format!("{} wrote the change itself: {}", senior.id, found.explanation);
        self.db.tx(|| -> Result<(), OfficeError> {
            self.complete(
                &asked.id,
                &prompts::shorten(&found.explanation, MAX_REASON),
                None,
            )?;
            if !found.checks.is_empty() {
                let known: HashMap<String, ValidationCommand> = c
                    .validation
                    .iter()
                    .map(|command| (command.run.clone(), command.clone()))
                    .collect();
                let checks: Vec<ValidationCommand> = found
                    .checks
                    .iter()
                    .map(|run| {
                        known.get(run).cloned().unwrap_or_else(|| ValidationCommand {
                            run: run.clone(),
                            timeout: 600,
                            must_match: None,
                        })
                    })
                    .collect();
                let mut amended = c.clone();
                amended.validation = checks;
                self.store.amend(&task.id, &amended)?;
                about += &format!(
                    "\nIt is judged by these checks now: {}",
                    found.checks.join("; ")
                );
            }
            self.mailbox.send(SendOptions {
                task_id: task.id.clone(),
                sender: ORCHESTRATOR.to_string(),
                recipient: task.agent_id.clone().unwrap_or_default(),
                r#type: MessageType::Finding,
                body: prompts::shorten(
                    &format!("{about}\nIf something is left to do, build on that."),
                    MAX_BODY,
                ),
                dedupe_key: Some(format!("rescue:{}", asked.id)),
                ..Default::default()
            })?;
            self.note("task.rescued", &task, &about, Some(&senior.id))?;
            self.store
                .start_over(&task.id, RESCUED, TaskFields::default())?;
            Ok(())
        })?;
        Ok(())
    }

    /// `writer`: who wrote the change, if it was not the agent of the task.
    pub async fn validate(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        attempt: &str,
        writer: Option<&str>,
    ) -> Result<(), OfficeError> {
        self.validate_cancel(job, task, agent, attempt, writer, CancellationToken::new())
            .await
    }

    pub(crate) async fn validate_cancel(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        attempt: &str,
        writer: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(), OfficeError> {
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        if self.store.get(&task.id)?.state == S::Running {
            self.store.transition(
                &task.id,
                S::Validating,
                "",
                TaskFields {
                    lease_owner: Some(Some(self.owner.clone())),
                    lease_expires: Some(Some(now() + self.settings.timing.lease)),
                    ..Default::default()
                },
            )?;
            self.wake();
        }
        let before = self.store.last_validation(&task.id)?;
        let writer = writer.filter(|name| !name.is_empty()).unwrap_or(&agent.id);
        let signed = self.author(job, Some(writer));
        let report = self
            .gate
            .judge(job, task, attempt, signed.as_ref(), cancel.clone())
            .await?;
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        self.store.record_validation(&task.id, attempt, &report)?;
        if !report.passed {
            if before
                .as_ref()
                .is_some_and(|before| before.fingerprint == report.fingerprint)
            {
                self.give_up(
                    &task.id,
                    &format!("no progress: {}", report.summary(Some(1000))),
                )?;
            } else {
                self.retry(
                    &task.id,
                    &format!("validation failed: {}", report.summary(Some(1000))),
                    false,
                )?;
            }
            return Ok(());
        }
        self.store.set_commit(&task.id, report.commit.as_deref())?;
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        self.review_or_merge_cancel(job, task, attempt, &report, cancel)
            .await?;
        Ok(())
    }

    pub async fn review_or_merge(
        &self,
        job: &Job,
        task: &Task,
        attempt: &str,
        report: &ValidationReport,
    ) -> Result<(), OfficeError> {
        self.review_or_merge_cancel(job, task, attempt, report, CancellationToken::new())
            .await
    }

    async fn review_or_merge_cancel(
        &self,
        job: &Job,
        task: &Task,
        attempt: &str,
        report: &ValidationReport,
        cancel: CancellationToken,
    ) -> Result<(), OfficeError> {
        let need = required_review(
            &task.contract,
            report.needs_review,
            &self.mode(&job.id)?,
        );
        let key = format!("review:{attempt}");
        if need == ReviewNeed::None || report.commit.is_none() {
            self.merge_cancel(job, &task.id, None, cancel).await?;
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        let why = self.ask_reviewer(task, need, &key).await?;
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        if !why.is_empty() {
            self.without_review(task, need, &why, &key).await?;
        }
        Ok(())
    }

    /// Create the review of a change, or say why there can be none.
    pub async fn ask_reviewer(
        &self,
        task: &Task,
        need: ReviewNeed,
        key: &str,
    ) -> Result<String, OfficeError> {
        let task = self.store.get(&task.id)?;
        let c = task.contract.clone();
        let reviewers = self.reviewers(&task, need)?;
        let Some(reviewer) = reviewers.first() else {
            return Ok(format!(
                "needs a {} review and no reviewer is available",
                need.as_str()
            ));
        };
        if need == ReviewNeed::Premium {
            let report = self.store.last_validation(&task.id)?;
            let shown = self.change(&task).await?;
            match prompts::review(
                reviewer,
                &task,
                &shown,
                report.as_ref(),
                true,
                "",
            ) {
                Ok(_) => {}
                Err(Incomplete(error)) => {
                    return Ok(format!(
                        "a {} reviewer cannot be shown everything: {error}",
                        need.as_str()
                    ));
                }
            }
        }
        let contract = TaskContract {
            objective: format!("Review: {}", first_line_prefix(&c.objective, 200)),
            specification: String::new(),
            kind: TaskKind::Review,
            change: None,
            role: reviewer.role,
            agent: None,
            permitted_paths: vec!["**".to_string()],
            acceptance_paths: Vec::new(),
            validation: Vec::new(),
            acceptance_criteria: Vec::new(),
            required_artifacts: Vec::new(),
            complexity: Level::Low,
            risk: if need == ReviewNeed::Premium {
                Level::High
            } else {
                Level::Low
            },
            data_policy: c.data_policy,
            deadline: c.deadline,
            budget: crate::models::Budget {
                max_attempts: 2,
                ..c.budget.clone()
            },
        };
        self.db.tx(|| -> Result<(), OfficeError> {
            self.store.internal(&task.id, &contract, key, None)?;
            if self.store.get(&task.id)?.state != S::Reviewing {
                self.store.transition(
                    &task.id,
                    S::Reviewing,
                    &format!("needs a {} review", need.as_str()),
                    TaskFields::default(),
                )?;
            }
            Ok(())
        })?;
        Ok(String::new())
    }

    /// A review that is needed cannot happen: a person decides, or, if the job works alone, the next best one does
    /// and in the end the checks, which have passed. The person reads about it in the report.
    pub async fn without_review(
        &self,
        task: &Task,
        need: ReviewNeed,
        why: &str,
        key: &str,
    ) -> Result<(), OfficeError> {
        if !self.mode(&task.job_id)?.alone {
            self.store.transition(
                &task.id,
                S::NeedsApproval,
                why,
                TaskFields::default(),
            )?;
            return Ok(());
        }
        if need == ReviewNeed::Premium {
            let why_peer = self
                .ask_reviewer(task, ReviewNeed::Peer, &format!("{key}:peer"))
                .await?;
            if why_peer.is_empty() {
                self.note(
                    "task.unreviewed",
                    task,
                    &format!("a junior reviewed it instead of a senior agent: {why}"),
                    None,
                )?;
                return Ok(());
            }
        }
        self.note(
            "task.unreviewed",
            task,
            &format!("merged after its checks without a review: {why}"),
            None,
        )?;
        let job = self.store.job(&task.job_id)?;
        self.merge(&job, &task.id, None).await?;
        Ok(())
    }

    fn review_step(&self, task: &Task, review: &Task) -> Result<Option<ReviewStep>, OfficeError> {
        if review.state == S::Completed {
            return Ok(Some(ReviewStep::Apply(review.clone())));
        }
        if matches!(review.state, S::Failed | S::Cancelled | S::NeedsHelp) {
            let why = format!("the review could not be completed: {}", review.reason);
            if self.mode(&task.job_id)?.alone {
                self.drop_tasks(std::slice::from_ref(review))?;
                if !self.remarks(review)?.is_empty() {
                    return Ok(Some(ReviewStep::MergeAnyway(why)));
                }
                let need = if review.contract.risk == Level::High {
                    ReviewNeed::Premium
                } else {
                    ReviewNeed::Peer
                };
                return Ok(Some(ReviewStep::WithoutReview {
                    need,
                    why,
                    key: format!("after:{}", review.id),
                }));
            }
            self.store.transition(
                &task.id,
                S::NeedsApproval,
                &why,
                TaskFields::default(),
            )?;
        }
        Ok(None)
    }

    async fn run_review_step(&self, task: &Task, step: ReviewStep) -> Result<(), OfficeError> {
        match step {
            ReviewStep::Apply(review) => self.apply_verdict(task, &review).await,
            ReviewStep::MergeAnyway(why) => self.merge_anyway(task, &why).await,
            ReviewStep::WithoutReview { need, why, key } => {
                self.without_review(task, need, &why, &key).await
            }
        }
    }

    pub async fn after_review(&self, task: &Task, review: &Task) -> Result<(), OfficeError> {
        let Some(step) = self.review_step(task, review)? else {
            return Ok(());
        };
        self.run_review_step(task, step).await
    }

    /// What a senior agent advised, or "" if it is not there any more.
    pub fn advice(&self, asked: &Task) -> Result<String, OfficeError> {
        let result = TurnResult {
            outcome: Outcome::Ok,
            text: self.result_text(&asked.id)?,
            structured: None,
            session_id: None,
            usage: Default::default(),
            detail: String::new(),
            retry_at: None,
        };
        match forms::read_advice(&result) {
            Ok(found) => Ok(found.advice),
            Err(FormError(_)) => Ok(String::new()),
        }
    }

    /// Those in which a peer asked for changes.
    pub fn peer_reviews(&self, task: &Task) -> Result<Vec<Task>, OfficeError> {
        let reviews: Vec<Task> = self
            .store
            .children(&task.id, TaskKind::Review)?
            .into_iter()
            .filter(|review| review.contract.risk != Level::High)
            .collect();
        let mut found = Vec::new();
        for review in reviews {
            if review.state != S::Completed {
                continue;
            }
            if let Some(verdict) = parse_verdict(&review.reason) {
                if !verdict.approved() {
                    found.push(review);
                }
            }
        }
        Ok(found)
    }

    /// What a peer said about the change, if `review` is the one in which a senior agent decides about that.
    pub fn remarks(&self, review: &Task) -> Result<String, OfficeError> {
        let subject = self
            .store
            .get(review.parent_id.as_deref().unwrap_or(""))?;
        if review.contract.risk != Level::High || subject.contract.risk == Level::High {
            return Ok(String::new());
        }
        let peers = self.peer_reviews(&subject)?;
        let verdict = peers
            .last()
            .and_then(|peer| parse_verdict(&peer.reason));
        Ok(verdict.map(|verdict| verdict.text()).unwrap_or_default())
    }

    /// Peers kept asking for changes, and nobody else can judge that. The checks have passed, so that decides.
    pub async fn merge_anyway(&self, task: &Task, why: &str) -> Result<(), OfficeError> {
        let peers = self.peer_reviews(task)?;
        let peer = peers.last().ok_or_else(|| {
            OfficeError::Invalid("there is no peer review that asked for changes".to_string())
        })?;
        let verdict = parse_verdict(&peer.reason);
        let said = verdict
            .map(|verdict| verdict.text())
            .unwrap_or_default();
        let agent = peer
            .agent_id
            .clone()
            .unwrap_or_else(|| "None".to_string());
        self.note(
            "task.remarks",
            task,
            &format!("merged, although {agent} still sees problems ({why}):\n{said}"),
            None,
        )?;
        let job = self.store.job(&task.job_id)?;
        self.merge(&job, &task.id, None).await?;
        Ok(())
    }

    pub async fn apply_verdict(&self, task: &Task, review: &Task) -> Result<(), OfficeError> {
        if let Some(hook) = self.apply_verdict_hook.borrow().clone() {
            hook(self)?;
        }
        let mode = self.mode(&task.job_id)?;
        let rounds = mode.rounds;
        let verdict = parse_verdict(&review.reason);
        let refused = !verdict.as_ref().is_some_and(|verdict| verdict.approved());
        let by_peer =
            task.contract.risk != Level::High && review.contract.risk != Level::High;
        if refused && by_peer {
            if let Some(rounds) = rounds {
                if self.peer_reviews(task)?.len() as i64 > rounds {
                    let why = self
                        .ask_reviewer(
                            task,
                            ReviewNeed::Premium,
                            &format!("second:{}", review.id),
                        )
                        .await?;
                    if !why.is_empty() {
                        self.merge_anyway(task, &why).await?;
                    }
                    return Ok(());
                }
            }
        }
        if !refused {
            if task.contract.risk == Level::High && mode.accept {
                let reviewed = format!(
                    "{} {}",
                    task.commit.as_deref().unwrap_or("None"),
                    review.id
                );
                self.db
                    .set_flag(&format!("reviewed:{}", task.id), Some(&reviewed))?;
                self.store.transition(
                    &task.id,
                    S::NeedsApproval,
                    &format!(
                        "{} approved it; you decide",
                        review.agent_id.as_deref().unwrap_or("None")
                    ),
                    TaskFields::default(),
                )?;
                return Ok(());
            }
            let job = self.store.job(&task.job_id)?;
            self.merge(&job, &task.id, Some(review)).await?;
            return Ok(());
        }
        let text = verdict
            .map(|verdict| verdict.text())
            .unwrap_or_else(|| "the verdict was lost".to_string());
        if let Some(agent_id) = task.agent_id.as_deref().filter(|agent| !agent.is_empty()) {
            let reviewer = review
                .agent_id
                .as_deref()
                .unwrap_or("None");
            self.mailbox.send(SendOptions {
                task_id: task.id.clone(),
                sender: ORCHESTRATOR.to_string(),
                recipient: agent_id.to_string(),
                r#type: MessageType::Finding,
                body: prompts::shorten(
                    &format!(
                        "{reviewer} reviewed your change and asks for corrections:\n{text}"
                    ),
                    MAX_BODY,
                ),
                dedupe_key: Some(format!("verdict:{}", review.id)),
                ..Default::default()
            })?;
        }
        self.retry(&task.id, "the review asked for changes", false)?;
        Ok(())
    }

    fn approval_step(&self, task: &Task) -> Result<Option<ApprovalStep>, OfficeError> {
        let flag = format!("approval:{}", task.id);
        let decision = self.db.flag(&flag)?;
        let Some(decision) = decision else {
            return Ok(None);
        };
        self.db.set_flag(&flag, None)?;
        self.db.event(
            "task.approval",
            EventAt {
                job: Some(task.job_id.clone()),
                task: Some(task.id.clone()),
                agent: Some("human".to_string()),
            },
            json!({"decision": decision}),
        )?;
        if decision != "approve" {
            self.store.transition(
                &task.id,
                S::Failed,
                "rejected by a person",
                TaskFields::default(),
            )?;
            return Ok(None);
        }
        if task.commit.is_none() {
            self.store.transition(
                &task.id,
                S::Ready,
                "approved by a person",
                TaskFields::default(),
            )?;
            return Ok(None);
        }
        let seen = self
            .db
            .flag(&format!("reviewed:{}", task.id))?
            .unwrap_or_default();
        let mut parts = seen.splitn(2, ' ');
        let commit = parts.next().unwrap_or("");
        let review_id = parts.next().unwrap_or("");
        let approved = if commit == option_text(task.commit.as_ref()) {
            Some(self.store.get(review_id)?)
        } else {
            None
        };
        let job = self.store.job(&task.job_id)?;
        Ok(Some(ApprovalStep {
            job,
            review: approved,
        }))
    }

    pub async fn after_approval(&self, task: &Task) -> Result<(), OfficeError> {
        let Some(step) = self.approval_step(task)? else {
            return Ok(());
        };
        self.merge(&step.job, &task.id, step.review.as_ref()).await
    }

    /// Bring a validated commit into the integration branch, or send the task back with the reason. `review` is the
    /// one that approved just this commit, if there was one.
    pub async fn merge(
        &self,
        job: &Job,
        task_id: &str,
        review: Option<&Task>,
    ) -> Result<(), OfficeError> {
        self.merge_cancel(job, task_id, review, CancellationToken::new())
            .await
    }

    pub(crate) async fn merge_cancel(
        &self,
        job: &Job,
        task_id: &str,
        review: Option<&Task>,
        cancel: CancellationToken,
    ) -> Result<(), OfficeError> {
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        let lock = {
            let mut locks = self.merging.borrow_mut();
            Rc::clone(
                locks
                    .entry(job.id.clone())
                    .or_insert_with(|| Rc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let _guard = match cancel.run_until_cancelled(lock.lock()).await {
            Some(guard) => guard,
            None => return Err(OfficeError::Cancelled),
        };
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        let task = self.store.get(task_id)?;
        if states::TERMINAL.contains(&task.state) {
            return Ok(());
        }
        if let Some(commit) = task.commit.as_deref().filter(|commit| !commit.is_empty()) {
            if !self.workspaces.is_merged(&job.id, commit).await? {
                let report = self.store.last_validation(task_id)?;
                let paths: Vec<String> = report
                    .as_ref()
                    .map(|report| report.changed_paths.clone())
                    .unwrap_or_default();
                let signed = match review {
                    Some(review) => self.store.signature(&review.id)?,
                    None => None,
                };
                let message = conventions::merge_message(&task.contract, &paths, signed.as_ref());
                let mut merge = self
                    .workspaces
                    .try_merge(&job.id, commit, &message)
                    .await?;
                if let Some(conflicts) = self.merge_conflict_once.borrow_mut().take() {
                    merge.conflicts = conflicts;
                }
                if !merge.conflicts.is_empty() {
                    self.retry(
                        task_id,
                        &format!(
                            "conflict with finished work in {}",
                            merge.conflicts.join(", ")
                        ),
                        false,
                    )?;
                    return Ok(());
                }
                if !merge.too_big.is_empty() {
                    let names = merge.too_big.join(", ");
                    self.retry(
                        task_id,
                        &format!(
                            "together with finished work, too big for git (over 5 MB): {names}"
                        ),
                        false,
                    )?;
                    return Ok(());
                }
                let validated = report.as_ref().is_some_and(|report| {
                    report.passed && report.commit.as_deref() == Some(commit)
                });
                if merge.untested || !validated {
                    let (results, violations) = self
                        .gate
                        .check(
                            job,
                            &task,
                            &merge.new,
                            &format!("merged-{task_id}"),
                            cancel.clone(),
                        )
                        .await?;
                    if cancel.is_cancelled() {
                        return Err(OfficeError::Cancelled);
                    }
                    let failed: Vec<CommandResult> =
                        results.into_iter().filter(|result| !result.passed).collect();
                    if !violations.is_empty() || !failed.is_empty() {
                        let report = ValidationReport {
                            passed: false,
                            commit: task.commit.clone(),
                            violations,
                            commands: failed,
                            changed_paths: Vec::new(),
                            needs_review: false,
                            fingerprint: String::new(),
                            patch_path: None,
                        };
                        self.store.record_validation(task_id, "merge", &report)?;
                        self.retry(
                            task_id,
                            &format!(
                                "fails together with finished work: {}",
                                report.summary(Some(1000))
                            ),
                            false,
                        )?;
                        return Ok(());
                    }
                }
                // A person may have cancelled or changed the task while checks ran.
                let current = self.store.get(task_id)?;
                if current.state != task.state || current.commit != task.commit {
                    return Ok(());
                }
                self.workspaces.advance(&job.id, &merge).await?;
                let reviewer = review.and_then(|review| review.agent_id.clone());
                self.db.event(
                    "job.merged",
                    EventAt {
                        job: Some(job.id.clone()),
                        task: Some(task_id.to_string()),
                        agent: None,
                    },
                    json!({
                        "commit": task.commit,
                        "head": merge.new,
                        "reviewer": reviewer,
                    }),
                )?;
            }
        }
        self.complete(task_id, "", None)?;
        self.workspaces.remove(&job.id, task_id).await?;
        Ok(())
    }

    /// Continue a step that runs in the background: a mistake of the office itself ends it as a task that needs a
    /// person. Whatever happens, the task stops being followed and the office wakes up.
    pub async fn guard<F>(&self, task_id: &str, step: F) -> Result<(), OfficeError>
    where
        F: Future<Output = Result<(), OfficeError>>,
    {
        struct Cleanup<'a> {
            office: &'a Orchestrator,
            task_id: &'a str,
        }
        impl<'a> Drop for Cleanup<'a> {
            fn drop(&mut self) {
                self.office.following.borrow_mut().remove(self.task_id);
                self.office.wake();
            }
        }
        let _cleanup = Cleanup {
            office: self,
            task_id,
        };
        match super::run::isolate(step).await {
            Ok(()) => Ok(()),
            // Python's CancelledError is not an Exception: the step ends without giving up the task.
            Err(OfficeError::Cancelled) => Err(OfficeError::Cancelled),
            Err(error) => {
                log::error!("following up on {task_id}: {error}");
                self.give_up(task_id, &format!("{MISTAKE}{error}"))
            }
        }
    }
}

/// The follow-up path after a turn ended, as `_route` in the reference.
impl Orchestrator {
    pub async fn route(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        attempt: &str,
        result: &TurnResult,
        messages: &[Message],
    ) -> Result<(), OfficeError> {
        self.route_cancel(
            job,
            task,
            agent,
            attempt,
            result,
            messages,
            CancellationToken::new(),
        )
        .await
    }

    pub(crate) async fn route_cancel(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        attempt: &str,
        result: &TurnResult,
        messages: &[Message],
        cancel: CancellationToken,
    ) -> Result<(), OfficeError> {
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        if self.store.get(&task.id)?.state != S::Running {
            return Ok(());
        }
        match result.outcome {
            Outcome::Ok => self.providers.succeeded(&agent.provider)?,
            Outcome::Quota | Outcome::Unavailable | Outcome::Auth => {
                let status = self.providers.failed(
                    &agent.provider,
                    result.outcome,
                    &result.detail,
                    result.retry_at,
                )?;
                if WITHOUT_MEMORY.contains(&task.contract.kind)
                    && task
                        .contract
                        .agent
                        .as_deref()
                        .is_none_or(|agent| agent.is_empty())
                {
                    self.store.transition(
                        &task.id,
                        S::Ready,
                        &format!("{}: {}", agent.provider, result.detail),
                        TaskFields {
                            agent_id: Some(None),
                            ..Default::default()
                        },
                    )?;
                    return Ok(());
                }
                self.store.transition(
                    &task.id,
                    S::WaitingQuota,
                    &format!("{}: {}", agent.provider, result.detail),
                    TaskFields {
                        not_before: Some(status.down_until),
                        ..Default::default()
                    },
                )?;
                return Ok(());
            }
            Outcome::Budget => {
                self.give_up(&task.id, &result.detail)?;
                return Ok(());
            }
            _ => {
                self.retry(
                    &task.id,
                    &format!(
                        "{}: {}",
                        result.outcome.as_str(),
                        result.detail
                    ),
                    true,
                )?;
                return Ok(());
            }
        }
        if let Some(wait) = self
            .db
            .one("SELECT * FROM waits WHERE task_id = ?", &[&task.id])?
        {
            let on_task: Option<String> = wait.get("on_task");
            let on_agent: Option<String> = wait.get("on_agent");
            let task_id_wait = on_task.as_deref().filter(|name| !name.is_empty());
            let agent_wait = on_agent.as_deref().filter(|name| !name.is_empty());
            let state = if task_id_wait.is_some() {
                S::WaitingDependency
            } else {
                S::WaitingMessage
            };
            let target = task_id_wait.or(agent_wait).unwrap_or("None");
            self.store.transition(
                &task.id,
                state,
                &format!("waits for {target}"),
                TaskFields::default(),
            )?;
            return Ok(());
        }
        match task.contract.kind {
            TaskKind::Reply => self.finish_reply(task, agent, result, messages)?,
            TaskKind::Review => match parse_verdict(&result.text) {
                None => self.retry(
                    &task.id,
                    "the review did not end with a valid verdict",
                    false,
                )?,
                Some(verdict) => {
                    let signed = self.author(job, Some(&agent.id));
                    self.complete(&task.id, &verdict.stored(MAX_REASON), signed.as_ref())?;
                }
            },
            TaskKind::Plan => self.finish_plan(job, task, agent, result)?,
            TaskKind::Advice => self.finish_advice(task, agent, result)?,
            TaskKind::Rescue => self.finish_rescue(task, agent, result)?,
            TaskKind::Judge => match self.pulls.read(&job.id, result) {
                Err(crate::orchestrator::pull_requests::PullError::Form(error)) => {
                    self.retry(&task.id, &error.to_string(), false)?;
                }
                Err(error) => return Err(error.into()),
                Ok(found) => {
                    let reason = format!(
                        "{}: {}",
                        found.decision.replace('_', " "),
                        found.reason
                    );
                    let signed = self.author(job, Some(&agent.id));
                    self.complete(&task.id, &reason, signed.as_ref())?;
                }
            },
            TaskKind::Research => {
                if result.text.is_empty() {
                    self.retry(&task.id, "the answer was empty", false)?;
                } else {
                    self.complete(&task.id, "", None)?;
                }
            }
            _ => self.validate_cancel(job, task, agent, attempt, None, cancel).await?,
        }
        Ok(())
    }
}
