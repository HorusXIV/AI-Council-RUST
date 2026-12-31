//! Python module: `orchestrator/delivery.py`.
//!
//! The result of a finished job in the person's repository, as one new branch. That needs the person: either a command
//! now, or an agreement at the start of the job, which the office keeps when the job is finished.

use std::cell::RefCell;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::json;

use crate::config::Settings;
use crate::conventions;
use crate::db::{Database, DbError, EventAt};
use crate::mailbox::mailbox::{Decisions, MailboxError};
use crate::models::{ChangeType, Job, JobState, TaskState, INTERNAL};
use crate::orchestrator::store::{StoreError, TaskStore};
use crate::security::policy::Reach;
use crate::security::protected::redact;
use crate::workspace::{GitError, WorkspaceError, Workspaces};


pub type DeliverHook = Rc<
    dyn Fn(
        &Settings,
        &Rc<Database>,
        &str,
        Option<&str>,
        Option<bool>,
    ) -> Result<Delivered, DeliveryError>,
>;

thread_local! {
    static DELIVER_HOOK: RefCell<Option<DeliverHook>> = RefCell::new(None);
}

pub fn set_deliver_hook(hook: Option<DeliverHook>) {
    DELIVER_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

async fn deliver_call(
    settings: &Settings,
    db: &Rc<Database>,
    job_id: &str,
    branch: Option<&str>,
    again: Option<bool>,
) -> Result<Delivered, DeliveryError> {
    let hook = DELIVER_HOOK.with(|cell| cell.borrow().clone());
    if let Some(hook) = hook {
        return hook(settings, db, job_id, branch, again);
    }
    deliver(settings, db, job_id, branch, again).await
}

pub const AGREED: &str = "deliver:"; // and the id of the job

/// The text says why, for the person who asked.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NotPossible(pub String);

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    #[error(transparent)]
    NotPossible(#[from] NotPossible),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivered {
    pub source: PathBuf,
    pub branch: String,
    pub commit: String,
    /// for the pull request
    pub text: PathBuf,
}

impl fmt::Display for Delivered {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "The result is the branch {} in {}.\nText for the pull request: {}",
            self.branch,
            self.source.display(),
            self.text.display()
        )
    }
}

struct Description {
    title: String,
    branch: String,
    text: String,
}

/// The title, the branch and the text for the pull request of a job.
///
/// Private copy of `orchestrator/pull_requests.py::describe`, which is not ported yet.
fn describe(
    store: &TaskStore,
    decisions: &Decisions,
    job: &Job,
) -> Result<Description, DeliveryError> {
    let mut work: Vec<conventions::Work> = Vec::new();
    let mut types: Vec<ChangeType> = Vec::new();
    for task in store.tasks(Some(&job.id), &[])? {
        if task.contract.writes() {
            let report = store.last_validation(&task.id)?;
            let paths = report
                .as_ref()
                .map(|report| report.changed_paths.clone())
                .unwrap_or_default();
            let subject = conventions::subject(&task.contract, &paths);
            let reviewer = store.reviewer(&task.id)?;
            work.push((task.clone(), subject, reviewer, report));
            if task.state == TaskState::Completed {
                types.push(conventions::change_type(&task.contract, &paths));
            }
        }
    }
    let objective = conventions::first_line(&job.objective);
    let title = if work.len() == 1 {
        work[0].1.clone()
    } else {
        conventions::shorten(&objective, conventions::MAX_SUBJECT)
    };
    let title = conventions::harmless(&title);
    let found = decisions.list(&job.id, Reach::Machine, true)?;
    let text = conventions::pull_request(job, &work, &found);
    let branch = conventions::branch(conventions::leading_type(types), &job.objective);
    Ok(Description {
        title,
        branch,
        text: redact(&text),
    })
}

/// Adds the branch and changes nothing else there. `again`: it is fine if it is there with exactly this result.
pub async fn deliver(
    settings: &Settings,
    db: &Rc<Database>,
    job_id: &str,
    branch: Option<&str>,
    again: Option<bool>,
) -> Result<Delivered, DeliveryError> {
    let store = TaskStore::new(Rc::clone(db));
    let workspaces = Workspaces::new(settings.worktrees());
    let job = store.job(job_id)?;
    if job.state != JobState::Finished {
        return Err(NotPossible(format!(
            "{job_id} is {}; only the result of a finished job can be delivered",
            job.state
        ))
        .into());
    }
    if !workspaces.repo(job_id).exists() {
        return Err(NotPossible(format!(
            "the clone of {job_id} was removed, because the job was over long ago"
        ))
        .into());
    }
    if workspaces.commits(job_id, &job.base_commit).await? <= 0 {
        return Err(NotPossible(format!("{job_id} changed nothing")).into());
    }
    let decisions = Decisions::new(Rc::clone(db), TaskStore::new(Rc::clone(db)));
    let about = describe(&store, &decisions, &job)?;
    let branch = match branch {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => about.branch.clone(),
    };
    let source = PathBuf::from(&job.source_repo);
    let commit = workspaces
        .deliver(job_id, &source, &branch, &job.base_commit, again)
        .await?;
    let text = settings.artifacts().join(job_id).join("pull-request.md");
    if let Some(parent) = text.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&text, format!("# {}\n\n{}", about.title, about.text))?;
    db.event(
        "job.delivered",
        EventAt {
            job: Some(job_id.to_string()),
            task: None,
            agent: None,
        },
        json!({"branch": branch}),
    )?;
    Ok(Delivered {
        source,
        branch,
        commit,
        text,
    })
}

/// The person wants the result as a branch as soon as the job is finished.
pub fn agree(db: &Database, job_id: &str) -> Result<(), DbError> {
    db.set_flag(&format!("{AGREED}{job_id}"), Some("yes"))
}

/// Finished jobs whose result was agreed on and is not delivered yet.
pub fn due(db: &Database) -> Result<Vec<String>, DbError> {
    let sql = "SELECT id FROM jobs WHERE state = ? AND EXISTS (SELECT 1 FROM flags WHERE name = ? || jobs.id)";
    let rows = db.all(sql, &[&JobState::Finished.as_str(), &AGREED])?;
    Ok(rows.iter().map(|row| row.get("id")).collect())
}

/// What the office did about the result of a job on its own, or "" if nothing was agreed on.
pub fn outcome(db: &Database, job_id: &str) -> Result<String, DbError> {
    let row = db.one(
        concat!(
            "SELECT e.kind, j.source_repo, json_extract(e.data, '$.branch') AS branch, ",
            "json_extract(e.data, '$.text') AS text ",
            "FROM events e JOIN jobs j ON j.id = e.job_id WHERE e.job_id = ? ",
            "AND e.kind IN ('job.delivered', 'job.undelivered') ORDER BY e.seq DESC LIMIT 1"
        ),
        &[&job_id],
    )?;
    let Some(row) = row else {
        return Ok(String::new());
    };
    let kind: String = row.get("kind");
    if kind == "job.delivered" {
        let branch: Option<String> = row.get("branch");
        let source: String = row.get("source_repo");
        return Ok(format!(
            "The result is the branch {} in {source}.",
            branch.unwrap_or_default()
        ));
    }
    let text: Option<String> = row.get("text");
    Ok(format!(
        "The result is not in your repository: {}\nTake it with `ai-council deliver {job_id}`.",
        text.unwrap_or_default()
    ))
}

fn short_id(job_id: &str) -> String {
    let chars: Vec<char> = job_id.chars().collect();
    let start = chars.len().saturating_sub(6);
    chars[start..].iter().collect()
}

/// Does what was agreed, once. If a crash interrupts it, the same again leads to the same branch. A result with
/// parts missing, or one that cannot be delivered, waits for the person, and the event says why.
pub async fn keep(settings: &Settings, db: &Rc<Database>, job_id: &str) -> Result<(), DbError> {
    let result: Result<(), DeliveryError> = async {
        let store = TaskStore::new(Rc::clone(db));
        let work: Vec<_> = store
            .tasks(Some(job_id), &[])?
            .into_iter()
            .filter(|task| !INTERNAL.contains(&task.contract.kind))
            .collect();
        let missing: Vec<String> = work
            .iter()
            .filter(|task| task.state != TaskState::Completed)
            .map(|task| task.id.clone())
            .collect();
        if !missing.is_empty() {
            return Err(NotPossible(format!(
                "not everything was done: {}",
                missing.join(", ")
            ))
            .into());
        }
        match deliver_call(settings, db, job_id, None, Some(true)).await {
            Err(DeliveryError::Workspace(WorkspaceError::Source(_))) => {
                let store = TaskStore::new(Rc::clone(db));
                let decisions = Decisions::new(Rc::clone(db), TaskStore::new(Rc::clone(db)));
                let job = store.job(job_id)?;
                let name = describe(&store, &decisions, &job)?.branch;
                deliver_call(
                    settings,
                    db,
                    job_id,
                    Some(&format!("{name}-{}", short_id(job_id))),
                    Some(true),
                )
                .await?;
            }
            other => {
                other?;
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        log::warn!("{job_id} was not delivered: {error}");
        db.event(
            "job.undelivered",
            EventAt {
                job: Some(job_id.to_string()),
                task: None,
                agent: None,
            },
            json!({"text": error.to_string()}),
        )?;
    }
    db.set_flag(&format!("{AGREED}{job_id}"), None)?;
    Ok(())
}
