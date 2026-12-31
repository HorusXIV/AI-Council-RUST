//! Python module: `orchestrator/pull_requests.py`.
//!
//! Pull requests: from the finished work of a job to the merge on GitHub.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::path::Path;
use std::rc::Rc;
use std::str::FromStr;

use async_trait::async_trait;
use rusqlite::ToSql;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Settings;
use crate::conventions;
use crate::db::{Database, DbError, EventAt, Row};
use crate::github::{Checks, GitHub, GitHubError, PullRequest, Review};
use crate::mailbox::mailbox::{Decisions, MailboxError};
use crate::models::{
    now, parse, AgentDef, Budget, ChangeType, DataPolicy, Job, JobState, Level, Outcome, Pull,
    PullState, Role, Task, TaskContract, TaskGraph, TaskKind, TaskSpec, TaskState, TurnResult,
    Usage, ValidationCommand, INTERNAL,
};
use crate::orchestrator::forms::{self, FormError, Judgement};
use crate::orchestrator::prompts::{self, Incomplete};
use crate::orchestrator::states;
use crate::orchestrator::store::{StoreError, TaskStore};
use crate::remote::{self, Origin, RemoteError};
use crate::security::policy::{Reach, strictest};
use crate::security::protected::redact;
use crate::workspace::{GitError, Shown, SourceError, WorkspaceError, Workspaces};

pub use crate::models::PullState as P;

pub const MAX_ROUNDS: i64 = 2; // decisions of senior agents about one pull request
pub const MAX_FAILURES: i64 = 8; // in a row, which takes about an hour
pub const RETRY: f64 = 30.0; // seconds, doubled each time
pub const LOOK_AT_PERSONS: f64 = 600.0; // seconds
pub const OVER: &[PullState] = &[PullState::Merged, PullState::Closed];

/// The text says why.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NeedsPerson(pub String);

/// Somebody else changed the job or its pull request during a step, so the step ends without doing anything more.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("overtaken")]
pub struct Overtaken;

#[derive(Debug, thiserror::Error)]
pub enum PullError {
    #[error(transparent)]
    NeedsPerson(#[from] NeedsPerson),
    #[error(transparent)]
    Overtaken(#[from] Overtaken),
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error(transparent)]
    Form(#[from] FormError),
    #[error(transparent)]
    Incomplete(#[from] Incomplete),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Internal(String),
}

impl PullError {
    fn is_person_or_source(&self) -> bool {
        matches!(self, PullError::NeedsPerson(_) | PullError::Source(_))
            || matches!(self, PullError::Workspace(WorkspaceError::Source(_)))
    }

    fn is_github_or_git(&self) -> bool {
        matches!(self, PullError::GitHub(_) | PullError::Git(_))
            || matches!(
                self,
                PullError::Workspace(
                    WorkspaceError::Git(_) | WorkspaceError::InTheWay(_)
                )
            )
    }

    fn is_temporary(&self) -> bool {
        match self {
            PullError::Git(_) => true,
            PullError::Workspace(
                WorkspaceError::Git(_) | WorkspaceError::InTheWay(_),
            ) => true,
            PullError::GitHub(error) => _temporary(error),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Description {
    pub title: String,
    pub branch: String,
    pub text: String,
}

/// The title, the branch and the text for the pull request of a job.
pub fn describe(
    store: &TaskStore,
    decisions: &Decisions,
    job: &Job,
) -> Result<Description, PullError> {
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

/// What happens with a pull request, for a person; it follows after its name.
pub fn doing(state: PullState, number: Option<i64>) -> &'static str {
    match state {
        PullState::Working => "is opened when the work is finished",
        PullState::Reviewing => "waits for Copilot",
        PullState::Judging => "waits for the decision of a senior agent",
        PullState::Fixing => "is being corrected",
        PullState::Merging => "is approved and waits for the checks on GitHub",
        PullState::Person => "needs you",
        PullState::Merged => "is merged",
        PullState::Closed => {
            if number.unwrap_or(0) != 0 {
                "is closed"
            } else {
                "was not needed"
            }
        }
    }
}

fn py_option_i64(value: Option<i64>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => "None".to_string(),
    }
}

fn pull_from_row(row: &Row) -> Result<Pull, PullError> {
    let state_text: String = row.get("state");
    let state = PullState::from_str(&state_text).map_err(PullError::Internal)?;
    let again: i64 = row.get("again");
    Ok(Pull {
        job_id: row.get("job_id"),
        repository: row.get("repository"),
        base: row.get("base"),
        branch: row.get("branch"),
        head: row.get("head"),
        number: row.get("number"),
        url: row.get("url"),
        title: row.get("title"),
        state,
        note: row.get("note"),
        since: row.get("since"),
        next_look: row.get("next_look"),
        failures: row.get("failures"),
        task_id: row.get("task_id"),
        asked: row.get("asked"),
        review: row.get("review"),
        judged: row.get("judged"),
        rounds: row.get("rounds"),
        again: again != 0,
    })
}

/// The stored pull requests, also for processes that only show them.
pub struct Pulls {
    pub db: Rc<Database>,
}

impl Pulls {
    pub fn new(db: Rc<Database>) -> Self {
        Self { db }
    }

    pub fn add<O: Borrow<Origin>>(
        &self,
        job_id: &str,
        origin: O,
    ) -> Result<(), PullError> {
        let origin = origin.borrow();
        let since = now();
        self.db.execute(
            "INSERT INTO pull_requests (job_id, repository, base, branch, head, number, url, title, state, note, since, next_look, failures, task_id, asked, review, judged, rounds, again) VALUES (?, ?, ?, '', '', NULL, '', '', 'working', '', ?, 0, 0, NULL, 0, '', '', 0, 0)",
            &[&job_id, &origin.repository, &origin.base, &since],
        )?;
        Ok(())
    }

    pub fn get(&self, job_id: &str) -> Result<Option<Pull>, PullError> {
        Ok(self
            ._read("WHERE job_id = ?", &[&job_id])?
            .into_iter()
            .next())
    }

    pub fn all(&self) -> Result<Vec<Pull>, PullError> {
        self._read("", &[])
    }

    pub fn _read(
        &self,
        where_clause: &str,
        params: &[&dyn ToSql],
    ) -> Result<Vec<Pull>, PullError> {
        let sql = format!("SELECT * FROM pull_requests {where_clause}");
        self.db
            .all(&sql, params)?
            .iter()
            .map(pull_from_row)
            .collect()
    }

    /// Store the pull request; with a state, also that it goes on there. Overtaken if it went on without us.
    pub fn save(
        &self,
        pull: &mut Pull,
        state: Option<PullState>,
        note: &str,
    ) -> Result<(), PullError> {
        let was_state = pull.state;
        let was_since = pull.since;
        if let Some(new_state) = state {
            pull.state = new_state;
            pull.note = note.to_string();
            pull.since = now();
            pull.next_look = 0.0;
            pull.failures = 0;
        }
        let state_text = pull.state.as_str();
        let was_state_text = was_state.as_str();
        let task_id = pull.task_id.clone();
        let number = pull.number;
        let again = pull.again as i64;
        let values: Vec<&dyn ToSql> = vec![
            &pull.repository,
            &pull.base,
            &pull.branch,
            &pull.head,
            &number,
            &pull.url,
            &pull.title,
            &state_text,
            &pull.note,
            &pull.since,
            &pull.next_look,
            &pull.failures,
            &task_id,
            &pull.asked,
            &pull.review,
            &pull.judged,
            &pull.rounds,
            &again,
        ];
        self.db.tx(|| -> Result<(), PullError> {
            let mut params = values.clone();
            params.push(&pull.job_id);
            params.push(&was_state_text);
            params.push(&was_since);
            let done = self.db.execute(
                "UPDATE pull_requests SET repository = ?, base = ?, branch = ?, head = ?, number = ?, url = ?, title = ?, state = ?, note = ?, since = ?, next_look = ?, failures = ?, task_id = ?, asked = ?, review = ?, judged = ?, rounds = ?, again = ? WHERE job_id = ? AND state = ? AND since = ?",
                &params,
            )?;
            if done == 0 {
                return Err(Overtaken.into());
            }
            if let Some(new_state) = state {
                self.db.event(
                    &format!("pull.{}", new_state.as_str()),
                    EventAt {
                        job: Some(pull.job_id.clone()),
                        ..Default::default()
                    },
                    json!({"number": pull.number, "url": pull.url, "note": note}),
                )?;
            }
            Ok(())
        })?;
        Ok(())
    }
}

/// The methods of `github.GitHub` that moving pull requests on needs.
#[async_trait(?Send)]
pub trait GitHubApi {
    async fn find(
        &self,
        repo: &str,
        branch: &str,
    ) -> Result<Option<PullRequest>, GitHubError>;
    async fn open(
        &self,
        repo: &str,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, GitHubError>;
    async fn look(&self, repo: &str, number: i64) -> Result<PullRequest, GitHubError>;
    async fn contains(
        &self,
        repo: &str,
        branch: &str,
        commit: &str,
    ) -> Result<bool, GitHubError>;
    async fn checks(
        &self,
        repo: &str,
        commit: &str,
    ) -> Result<(Checks, Vec<String>), GitHubError>;
    async fn request_copilot(
        &self,
        repo: &str,
        number: i64,
        effort: Option<&str>,
    ) -> Result<(), GitHubError>;
    async fn copilot_review(
        &self,
        repo: &str,
        number: i64,
    ) -> Result<Option<Review>, GitHubError>;
    async fn objections(&self, repo: &str, number: i64) -> Result<Vec<String>, GitHubError>;
    async fn commented(
        &self,
        repo: &str,
        number: i64,
        mark: &str,
    ) -> Result<bool, GitHubError>;
    async fn comment(
        &self,
        repo: &str,
        number: i64,
        text: &str,
    ) -> Result<(), GitHubError>;
    async fn merge(
        &self,
        repo: &str,
        number: i64,
        head: &str,
        message: &str,
    ) -> Result<(), GitHubError>;
}

#[async_trait(?Send)]
impl GitHubApi for GitHub {
    async fn find(
        &self,
        repo: &str,
        branch: &str,
    ) -> Result<Option<PullRequest>, GitHubError> {
        GitHub::find(self, repo, branch).await
    }

    async fn open(
        &self,
        repo: &str,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, GitHubError> {
        GitHub::open(self, repo, branch, base, title, body).await
    }

    async fn look(&self, repo: &str, number: i64) -> Result<PullRequest, GitHubError> {
        GitHub::look(self, repo, number).await
    }

    async fn contains(
        &self,
        repo: &str,
        branch: &str,
        commit: &str,
    ) -> Result<bool, GitHubError> {
        GitHub::contains(self, repo, branch, commit).await
    }

    async fn checks(
        &self,
        repo: &str,
        commit: &str,
    ) -> Result<(Checks, Vec<String>), GitHubError> {
        GitHub::checks(self, repo, commit).await
    }

    async fn request_copilot(
        &self,
        repo: &str,
        number: i64,
        effort: Option<&str>,
    ) -> Result<(), GitHubError> {
        GitHub::request_copilot(self, repo, number, effort).await
    }

    async fn copilot_review(
        &self,
        repo: &str,
        number: i64,
    ) -> Result<Option<Review>, GitHubError> {
        GitHub::copilot_review(self, repo, number).await
    }

    async fn objections(&self, repo: &str, number: i64) -> Result<Vec<String>, GitHubError> {
        GitHub::objections(self, repo, number).await
    }

    async fn commented(
        &self,
        repo: &str,
        number: i64,
        mark: &str,
    ) -> Result<bool, GitHubError> {
        GitHub::commented(self, repo, number, mark).await
    }

    async fn comment(
        &self,
        repo: &str,
        number: i64,
        text: &str,
    ) -> Result<(), GitHubError> {
        GitHub::comment(self, repo, number, text).await
    }

    async fn merge(
        &self,
        repo: &str,
        number: i64,
        head: &str,
        message: &str,
    ) -> Result<(), GitHubError> {
        GitHub::merge(self, repo, number, head, message).await
    }
}

#[async_trait(?Send)]
impl<T: GitHubApi + ?Sized> GitHubApi for Rc<T> {
    async fn find(
        &self,
        repo: &str,
        branch: &str,
    ) -> Result<Option<PullRequest>, GitHubError> {
        GitHubApi::find(&**self, repo, branch).await
    }

    async fn open(
        &self,
        repo: &str,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, GitHubError> {
        GitHubApi::open(&**self, repo, branch, base, title, body).await
    }

    async fn look(&self, repo: &str, number: i64) -> Result<PullRequest, GitHubError> {
        GitHubApi::look(&**self, repo, number).await
    }

    async fn contains(
        &self,
        repo: &str,
        branch: &str,
        commit: &str,
    ) -> Result<bool, GitHubError> {
        GitHubApi::contains(&**self, repo, branch, commit).await
    }

    async fn checks(
        &self,
        repo: &str,
        commit: &str,
    ) -> Result<(Checks, Vec<String>), GitHubError> {
        GitHubApi::checks(&**self, repo, commit).await
    }

    async fn request_copilot(
        &self,
        repo: &str,
        number: i64,
        effort: Option<&str>,
    ) -> Result<(), GitHubError> {
        GitHubApi::request_copilot(&**self, repo, number, effort).await
    }

    async fn copilot_review(
        &self,
        repo: &str,
        number: i64,
    ) -> Result<Option<Review>, GitHubError> {
        GitHubApi::copilot_review(&**self, repo, number).await
    }

    async fn objections(&self, repo: &str, number: i64) -> Result<Vec<String>, GitHubError> {
        GitHubApi::objections(&**self, repo, number).await
    }

    async fn commented(
        &self,
        repo: &str,
        number: i64,
        mark: &str,
    ) -> Result<bool, GitHubError> {
        GitHubApi::commented(&**self, repo, number, mark).await
    }

    async fn comment(
        &self,
        repo: &str,
        number: i64,
        text: &str,
    ) -> Result<(), GitHubError> {
        GitHubApi::comment(&**self, repo, number, text).await
    }

    async fn merge(
        &self,
        repo: &str,
        number: i64,
        head: &str,
        message: &str,
    ) -> Result<(), GitHubError> {
        GitHubApi::merge(&**self, repo, number, head, message).await
    }
}

/// The parts of the office that pull requests need: the agents that may decide in a job, and the answer to a task.
pub trait PullOffice {
    fn seniors(&self, job: &Job) -> Vec<AgentDef>;
    fn result(&self, task_id: &str) -> String;
}

/// Moves pull requests on. `seniors` are the agents that may decide in a job, `result` is the answer to a task.
pub struct PullRequests {
    pub pulls: Pulls,
    pub settings: Rc<Settings>,
    pub store: TaskStore,
    pub decisions: Decisions,
    pub workspaces: Rc<Workspaces>,
    pub github: Rc<dyn GitHubApi>,
    pub seniors: Rc<dyn Fn(&Job) -> Vec<AgentDef>>,
    pub result: RefCell<Rc<dyn Fn(&str) -> String>>,
    /// Seconds, doubled with each failure (normally `RETRY`).
    pub retry: f64,
    /// Seconds (normally `LOOK_AT_PERSONS`).
    pub look_at_persons: f64,
    /// Test seams to change the delays on an already shared office.
    pub retry_override: Cell<Option<f64>>,
    pub look_at_persons_override: Cell<Option<f64>>,
    /// Test seams for things Python tests monkeypatch on other modules.
    pub commits_hook: RefCell<Option<Rc<dyn Fn(&str, &str) -> Result<i64, GitError>>>>,
    pub keys_before: RefCell<Option<Rc<dyn Fn()>>>,
    pub shown_before: RefCell<Option<Rc<dyn Fn()>>>,
    pub policies_hook: RefCell<Option<Rc<dyn Fn(&str) -> Vec<DataPolicy>>>>,
    pub before_ask_senior: RefCell<Option<Rc<dyn Fn(&Job, &Pull, &str)>>>,
    pub before_act_on_judgement: RefCell<Option<Rc<dyn Fn()>>>,
    pub max_prompt: Cell<usize>,
}

impl Deref for PullRequests {
    type Target = Pulls;

    fn deref(&self) -> &Pulls {
        &self.pulls
    }
}

impl PullRequests {
    pub fn new<G, S, R>(
        settings: impl Into<Rc<Settings>>,
        store: TaskStore,
        decisions: Decisions,
        workspaces: impl Into<Rc<Workspaces>>,
        github: G,
        seniors: S,
        result: R,
    ) -> Self
    where
        G: GitHubApi + 'static,
        S: Fn(&Job) -> Vec<AgentDef> + 'static,
        R: Fn(&str) -> String + 'static,
    {
        let pulls = Pulls::new(Rc::clone(&store.db));
        Self {
            pulls,
            settings: settings.into(),
            store,
            decisions,
            workspaces: workspaces.into(),
            github: Rc::new(github),
            seniors: Rc::new(seniors),
            result: RefCell::new(Rc::new(result)),
            retry: RETRY,
            look_at_persons: LOOK_AT_PERSONS,
            retry_override: Cell::new(None),
            look_at_persons_override: Cell::new(None),
            commits_hook: RefCell::new(None),
            keys_before: RefCell::new(None),
            shown_before: RefCell::new(None),
            policies_hook: RefCell::new(None),
            before_ask_senior: RefCell::new(None),
            before_act_on_judgement: RefCell::new(None),
            max_prompt: Cell::new(prompts::MAX_PROMPT),
        }
    }

    pub fn from_rc(
        settings: impl Into<Rc<Settings>>,
        store: TaskStore,
        decisions: Decisions,
        workspaces: impl Into<Rc<Workspaces>>,
        github: Rc<dyn GitHubApi>,
        seniors: Rc<dyn Fn(&Job) -> Vec<AgentDef>>,
        result: Rc<dyn Fn(&str) -> String>,
    ) -> Self {
        let mut made = Self::new(settings, store, decisions, workspaces, GitHub::default(), move |_| Vec::new(), |_| String::new());
        made.github = github;
        made.seniors = seniors;
        made.result = RefCell::new(result);
        made
    }

    pub fn set_result(&self, result: Rc<dyn Fn(&str) -> String>) {
        *self.result.borrow_mut() = result;
    }

    pub fn set_retry(&self, seconds: f64) {
        self.retry_override.set(Some(seconds));
    }

    pub fn set_look_at_persons(&self, seconds: f64) {
        self.look_at_persons_override.set(Some(seconds));
    }

    fn retry_seconds(&self) -> f64 {
        self.retry_override.get().unwrap_or(self.retry)
    }

    fn look_at_persons_seconds(&self) -> f64 {
        self.look_at_persons_override
            .get()
            .unwrap_or(self.look_at_persons)
    }

    fn result_text(&self, task_id: &str) -> String {
        let result = self.result.borrow().clone();
        result(task_id)
    }

    pub fn with_office<G, O>(
        settings: impl Into<Rc<Settings>>,
        store: TaskStore,
        decisions: Decisions,
        workspaces: impl Into<Rc<Workspaces>>,
        github: G,
        office: O,
    ) -> Self
    where
        G: GitHubApi + 'static,
        O: PullOffice + 'static,
    {
        let office: Rc<dyn PullOffice> = Rc::new(office);
        let seniors = Rc::clone(&office);
        let result = office;
        Self::new(
            settings,
            store,
            decisions,
            workspaces,
            github,
            move |job| seniors.seniors(job),
            move |task_id| result.result(task_id),
        )
    }

    /// Those that can go on now.
    pub fn due(&self) -> Result<Vec<Pull>, PullError> {
        let at = now();
        let mut found = Vec::new();
        for pull in self.all()? {
            if pull.next_look <= at && self._ready(&pull)? {
                found.push(pull);
            }
        }
        Ok(found)
    }

    /// Whether something happens without a person, apart from the tasks.
    pub fn moving(&self) -> Result<bool, PullError> {
        for pull in self.all()? {
            if pull.state != PullState::Person && self._ready(&pull)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the work it waits for has ended.
    pub fn _ready(&self, pull: &Pull) -> Result<bool, PullError> {
        if OVER.contains(&pull.state) {
            return Ok(false);
        }
        if pull.state == PullState::Person {
            return Ok(true);
        }
        let job = self.store.job(&pull.job_id)?;
        if job.state != JobState::Active {
            return Ok(false);
        }
        if pull.state == PullState::Working {
            let tasks = self.store.tasks(Some(&pull.job_id), &[])?;
            return Ok(tasks
                .iter()
                .all(|task| states::TERMINAL.contains(&task.state)));
        }
        let waits = matches!(pull.state, PullState::Judging | PullState::Fixing);
        if !waits {
            return Ok(true);
        }
        let task = self
            .store
            .get(pull.task_id.as_deref().unwrap_or(""))?;
        Ok(states::TERMINAL.contains(&task.state))
    }

    pub async fn step(&self, pull: &mut Pull) -> Result<(), PullError> {
        match self._try(pull).await {
            Ok(()) => Ok(()),
            Err(PullError::Overtaken(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// One step. Problems with GitHub or the network are tried again later, other problems are for a person.
    pub async fn _try(&self, pull: &mut Pull) -> Result<(), PullError> {
        let outcome = self._step(pull).await;
        match outcome {
            Ok(()) => Ok(()),
            Err(PullError::Overtaken(error)) => Err(PullError::Overtaken(error)),
            Err(error) if error.is_person_or_source() => {
                let why = error.to_string();
                self._ask_person(pull, &why)
            }
            Err(error) if error.is_github_or_git() => {
                let why = error.to_string();
                pull.failures += 1;
                if !error.is_temporary() || pull.failures >= MAX_FAILURES {
                    self._ask_person(pull, &why)
                } else {
                    pull.note = format!("tries again: {why}");
                    pull.next_look = now()
                        + 900.0_f64.min(
                            self.retry_seconds() * 2_f64.powi(pull.failures as i32),
                        );
                    self.save(pull, None, "")
                }
            }
            Err(error) => {
                let why = error.to_string();
                log::error!("pull request of {}: {why}", pull.job_id);
                self._ask_person(pull, &format!("internal error: {why}"))
            }
        }
    }

    pub fn _ask_person(&self, pull: &mut Pull, why: &str) -> Result<(), PullError> {
        self.save(pull, Some(PullState::Person), why)?;
        pull.next_look = now() + self.look_at_persons_seconds();
        self.save(pull, None, "")
    }

    /// Comes right before everything that is sent or started, because GitHub can take long to answer.
    pub fn _still(&self, pull: &Pull) -> Result<(), PullError> {
        let job = self.store.job(&pull.job_id)?;
        let stored = self.get(&pull.job_id)?;
        let matches = stored
            .as_ref()
            .is_some_and(|stored| (stored.state, stored.since) == (pull.state, pull.since));
        if job.state != JobState::Active || !matches {
            return Err(Overtaken.into());
        }
        let mut policies = vec![job.data_policy];
        let policy_hook = self.policies_hook.borrow().clone();
        if let Some(hook) = policy_hook {
            policies.extend(hook(&job.id));
        } else {
            policies.extend(self.store.policies(&job.id)?);
        }
        if strictest(&policies) != DataPolicy::ExternalAllowed {
            return Err(NeedsPerson(
                "a part of the work may not leave this computer or FHNW, so nothing is sent to GitHub"
                    .to_string(),
            )
            .into());
        }
        Ok(())
    }

    pub fn _look_again(&self, pull: &mut Pull) -> Result<(), PullError> {
        pull.failures = 0;
        pull.note.clear();
        pull.next_look = now() + self.settings.github.look_every;
        self.save(pull, None, "")
    }

    pub async fn _step(&self, pull: &mut Pull) -> Result<(), PullError> {
        let job = self.store.job(&pull.job_id)?;
        if pull.state != PullState::Person {
            self._still(pull)?;
        }
        match pull.state {
            PullState::Working => self._open(&job, pull).await,
            PullState::Reviewing => self._wait_for_copilot(&job, pull).await,
            PullState::Judging => self._act_on_judgement(&job, pull).await,
            PullState::Fixing => self._show_fixes(&job, pull).await,
            PullState::Merging => self._merge(&job, pull).await,
            PullState::Person => {
                pull.next_look = now() + self.look_at_persons_seconds();
                self.save(pull, None, "")?;
                if pull.number.unwrap_or(0) != 0 {
                    match self._over(pull, None).await {
                        Ok(_) => {}
                        Err(PullError::GitHub(_)) => {}
                        Err(error) => return Err(error),
                    }
                }
                Ok(())
            }
            PullState::Merged | PullState::Closed => Ok(()),
        }
    }

    /// Whether a person merged or closed it in the meantime.
    pub async fn _over(
        &self,
        pull: &mut Pull,
        found: Option<&PullRequest>,
    ) -> Result<bool, PullError> {
        let looked;
        let found = match found {
            Some(found) => found,
            None => {
                looked = self
                    .github
                    .look(&pull.repository, pull.number.unwrap_or(0))
                    .await?;
                &looked
            }
        };
        if !found.open {
            let state = if found.merged {
                PullState::Merged
            } else {
                PullState::Closed
            };
            self.save(pull, Some(state), "by a person")?;
        }
        Ok(!found.open)
    }

    /// Whether GitHub still has what the office made: this branch, to be merged where it was meant to be, with our
    /// last commit or one of `also`.
    pub async fn _check(
        &self,
        job: &Job,
        pull: &Pull,
        found: &PullRequest,
        also: &[&str],
    ) -> Result<(), PullError> {
        if !found.own || found.branch != pull.branch {
            return Err(NeedsPerson(format!(
                "pull request {} is not about the branch {} of {}",
                found.number, pull.branch, pull.repository
            ))
            .into());
        }
        if found.base != pull.base {
            return Err(NeedsPerson(format!(
                "pull request {} goes into {} now, not into {}",
                found.number, found.base, pull.base
            ))
            .into());
        }
        let mut heads: Vec<&str> = vec![pull.head.as_str()];
        heads.extend_from_slice(also);
        if !heads.contains(&found.head.as_str()) {
            let tip = remote::tip(
                Path::new(&job.source_repo),
                &pull.repository,
                &pull.branch,
            )
            .await?;
            if !heads.contains(&tip.as_str()) {
                return Err(
                    NeedsPerson(format!("somebody else pushed to {}", pull.branch))
                        .into(),
                );
            }
            return Err(GitHubError::new(
                "GitHub has not noticed the last push yet",
                None,
            )
            .into());
        }
        Ok(())
    }

    /// What a person took out of the base on GitHub, or never sent there, must not get in with our commits.
    pub async fn _check_base(&self, job: &Job, pull: &Pull) -> Result<(), PullError> {
        if !self
            .github
            .contains(&pull.repository, &pull.base, &job.base_commit)
            .await?
        {
            return Err(NeedsPerson(format!(
                "the commit from which the job started is not in {} on GitHub any more",
                pull.base
            ))
            .into());
        }
        Ok(())
    }

    /// Only goes on if the pull request is still open and still ours.
    pub async fn _look(
        &self,
        job: &Job,
        pull: &mut Pull,
        also: &[&str],
    ) -> Result<(), PullError> {
        let found = self
            .github
            .look(&pull.repository, pull.number.unwrap_or(0))
            .await?;
        if self._over(pull, Some(&found)).await? {
            return Err(Overtaken.into());
        }
        self._check(job, pull, &found, also).await
    }

    // -- opening --------------------------------------------------------------------------------------

    pub async fn _open(&self, job: &Job, pull: &mut Pull) -> Result<(), PullError> {
        let commits = match self.commits_hook.borrow().clone() {
            Some(hook) => hook(&job.id, &job.base_commit)?,
            None => self.workspaces.commits(&job.id, &job.base_commit).await?,
        };
        if commits <= 0 {
            self.save(pull, Some(PullState::Closed), "nothing was changed")?;
            return Ok(());
        }
        let about = describe(&self.store, &self.decisions, job)?;
        self._push(job, pull, &about.branch).await?;
        let found = self._opened(pull, &about).await?;
        if self._over(pull, Some(&found)).await? {
            return Ok(());
        }
        self._check(job, pull, &found, &[]).await?;
        let tasks = self.store.tasks(Some(&job.id), &[])?;
        let left = tasks
            .iter()
            .filter(|task| _required(task) && task.state != TaskState::Completed)
            .count();
        if left > 0 {
            return Err(NeedsPerson(format!(
                "{left} of the tasks were not finished"
            ))
            .into());
        }
        let mut note = String::new();
        if job.copilot {
            match self._ask_copilot(job, pull).await {
                Ok(()) => {
                    self.save(pull, Some(PullState::Reviewing), "")?;
                    return Ok(());
                }
                Err(PullError::GitHub(error)) => {
                    if _temporary(&error) {
                        return Err(PullError::GitHub(error));
                    }
                    note = format!("without Copilot: {error}");
                }
                Err(error) => return Err(error),
            }
        }
        self._ask_senior(job, pull, &note).await
    }

    /// The pull request of the branch, which is opened if there is none.
    pub async fn _opened(
        &self,
        pull: &mut Pull,
        about: &Description,
    ) -> Result<PullRequest, PullError> {
        if pull.number.unwrap_or(0) != 0 {
            return Ok(self
                .github
                .look(&pull.repository, pull.number.unwrap_or(0))
                .await?);
        }
        let existing = self
            .github
            .find(&pull.repository, &pull.branch)
            .await?;
        let found = match existing {
            Some(found) if found.open || found.head == pull.head => found,
            _ => {
                self._still(pull)?;
                self.github
                    .open(
                        &pull.repository,
                        &pull.branch,
                        &pull.base,
                        &about.title,
                        &about.text,
                    )
                    .await?
            }
        };
        pull.number = Some(found.number);
        pull.url = found.url.clone();
        pull.title = about.title.clone();
        let number = pull.number;
        let job_id = pull.job_id.clone();
        let url = pull.url.clone();
        let title = pull.title.clone();
        self.pulls.db.tx(|| -> Result<(), PullError> {
            self.pulls.db.execute(
                "UPDATE pull_requests SET number = ?, url = ?, title = ?, state = iif(state = 'closed', 'person', state) WHERE job_id = ?",
                &[
                    &number as &dyn ToSql,
                    &url as &dyn ToSql,
                    &title as &dyn ToSql,
                    &job_id as &dyn ToSql,
                ],
            )?;
            Ok(())
        })?;
        Ok(found)
    }

    /// Bring the result to GitHub, to a branch that nobody else uses.
    pub async fn _push(
        &self,
        job: &Job,
        pull: &mut Pull,
        wanted: &str,
    ) -> Result<(), PullError> {
        let source = Path::new(&job.source_repo);
        let head = self.workspaces.head(&job.id, None).await?;
        if let Some(hook) = self.keys_before.borrow().clone() {
            hook();
        }
        let keys = self
            .workspaces
            .keys(&job.id, &job.base_commit, &head)
            .await?;
        if !keys.is_empty() {
            return Err(NeedsPerson(format!(
                "it is not sent to GitHub, because these hold a key: {}",
                keys.join(", ")
            ))
            .into());
        }
        self._check_base(job, pull).await?;
        let mut there = if !pull.branch.is_empty() {
            remote::tip(source, &pull.repository, &pull.branch).await?
        } else {
            String::new()
        };
        if pull.number.unwrap_or(0) != 0 {
            self._look(job, pull, &[head.as_str()]).await?;
        }
        if !pull.head.is_empty() && there != head && there != pull.head {
            return Err(NeedsPerson(if there.is_empty() {
                format!("somebody deleted {}", pull.branch)
            } else {
                format!("somebody pushed to {}", pull.branch)
            })
            .into());
        }
        if pull.head.is_empty()
            && (pull.branch.is_empty() || (there != "" && there != head))
        {
            let mut name = wanted.to_string();
            let mut number: i64 = 1;
            there = String::new();
            while !remote::tip(source, &pull.repository, &name)
                .await?
                .is_empty()
            {
                number += 1;
                name = format!("{wanted}-{number}");
            }
            pull.branch = name;
            self.save(pull, None, "")?;
        }
        if there != head {
            let objects = self.workspaces.repo(&job.id).join("objects");
            let check_pull = pull.clone();
            let pushed = remote::push(
                source,
                &pull.repository,
                &objects,
                &head,
                &pull.branch,
                &there,
                || self._still(&check_pull),
            )
            .await;
            match pushed {
                Ok(()) => {}
                Err(RemoteError::Check(error)) => return Err(error),
                Err(RemoteError::Workspace(error)) => return Err(error.into()),
            }
        }
        pull.head = head;
        self.save(pull, None, "")
    }

    /// At most once, because each review costs something.
    pub async fn _ask_copilot(&self, job: &Job, pull: &mut Pull) -> Result<(), PullError> {
        if pull.asked != 0.0
            || self
                .github
                .copilot_review(&pull.repository, pull.number.unwrap_or(0))
                .await?
                .is_some()
        {
            return Ok(());
        }
        self._look(job, pull, &[]).await?;
        self._still(pull)?;
        pull.asked = now();
        self.save(pull, None, "")?;
        match self
            .github
            .request_copilot(
                &pull.repository,
                pull.number.unwrap_or(0),
                self.settings.github.review_effort.as_deref(),
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                if error.status == Some(429) {
                    pull.asked = 0.0;
                    self.save(pull, None, "")?;
                }
                Err(error.into())
            }
        }
    }

    // -- deciding -------------------------------------------------------------------------------------

    pub async fn _wait_for_copilot(
        &self,
        job: &Job,
        pull: &mut Pull,
    ) -> Result<(), PullError> {
        self._look(job, pull, &[]).await?;
        let mut found = self
            .github
            .copilot_review(&pull.repository, pull.number.unwrap_or(0))
            .await?;
        if found.is_none()
            && now() - pull.since <= self.settings.github.wait_for_copilot
        {
            self._look_again(pull)?;
            return Ok(());
        }
        let mut note = if found.is_none() {
            "without Copilot, which did not answer in time".to_string()
        } else {
            String::new()
        };
        if found.as_ref().is_some_and(|review| review.refused) {
            let review = found.take().expect("refused review");
            note = format!(
                "without Copilot: {}",
                redact(&review.body).chars().take(300).collect::<String>()
            );
        }
        pull.review = match &found {
            Some(review) => serde_json::to_string(review)
                .map_err(|error| PullError::Internal(error.to_string()))?,
            None => String::new(),
        };
        self._ask_senior(job, pull, &note).await
    }

    pub async fn _ask_senior(
        &self,
        job: &Job,
        pull: &mut Pull,
        note: &str,
    ) -> Result<(), PullError> {
        if let Some(hook) = self.before_ask_senior.borrow().clone() {
            hook(job, pull, note);
        }
        let seniors = (self.seniors)(job);
        if seniors.is_empty() {
            return Err(NeedsPerson(
                "no senior agent may decide about it; review and merge it yourself"
                    .to_string(),
            )
            .into());
        }
        if pull.rounds >= MAX_ROUNDS {
            return Err(NeedsPerson(format!(
                "it is still not good enough after {MAX_ROUNDS} decisions of senior agents"
            ))
            .into());
        }
        match self._question(job, pull, &seniors[0], true, "").await {
            Ok(_) => {}
            Err(PullError::Incomplete(error)) => {
                return Err(NeedsPerson(format!(
                    "it is too large for a senior agent: {error}"
                ))
                .into());
            }
            Err(error) => return Err(error),
        }
        let contract = TaskContract {
            objective: format!(
                "Decide about pull request {}",
                py_option_i64(pull.number)
            ),
            specification: String::new(),
            kind: TaskKind::Judge,
            change: None,
            role: Role::SeniorReviewer,
            agent: None,
            permitted_paths: vec!["**".to_string()],
            acceptance_paths: Vec::new(),
            validation: Vec::new(),
            acceptance_criteria: Vec::new(),
            required_artifacts: Vec::new(),
            complexity: Level::Low,
            risk: Level::Medium,
            data_policy: DataPolicy::Unset,
            deadline: None,
            budget: Budget {
                max_attempts: 2,
                ..Budget::default()
            },
        };
        self._look(job, pull, &[]).await?;
        self._continue_with(job, pull, PullState::Judging, contract, note)
    }

    pub fn _continue_with(
        &self,
        job: &Job,
        pull: &mut Pull,
        state: PullState,
        contract: TaskContract,
        note: &str,
    ) -> Result<(), PullError> {
        self.pulls.db.tx(|| -> Result<(), PullError> {
            self._still(pull)?;
            let graph = TaskGraph {
                tasks: vec![TaskSpec {
                    key: "t".to_string(),
                    depends_on: Vec::new(),
                    priority: 0,
                    contract,
                }],
            };
            let ids = self.store.submit(&job.id, &graph)?;
            let task_id = ids
                .get("t")
                .cloned()
                .ok_or_else(|| PullError::Internal("task id missing".to_string()))?;
            pull.task_id = Some(task_id);
            self.save(pull, Some(state), note)?;
            Ok(())
        })
    }

    /// What the senior agent is told.
    pub async fn prompt(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        written: bool,
    ) -> Result<String, PullError> {
        let pull = self
            .get(&job.id)?
            .ok_or_else(|| PullError::Invalid(format!("{} has no pull request", job.id)))?;
        let reason = if task.attempts != 0 {
            task.reason.as_str()
        } else {
            ""
        };
        self._question(job, &pull, agent, written, reason).await
    }

    pub async fn _question(
        &self,
        job: &Job,
        pull: &Pull,
        agent: &AgentDef,
        written: bool,
        reason: &str,
    ) -> Result<String, PullError> {
        let about = describe(&self.store, &self.decisions, job)?;
        let shown = self._shown(job, pull).await?;
        let review = _review(pull)?;
        let earlier = if !pull.judged.is_empty() {
            self._last_judgement(job)?
        } else {
            String::new()
        };
        let schema = forms::SCHEMAS
            .get(&TaskKind::Judge)
            .expect("judge schema");
        prompts::judge_limit(
            agent,
            pull,
            &job.objective,
            &about.text,
            &shown,
            review.as_ref(),
            schema,
            written,
            &earlier,
            reason,
            self.max_prompt.get(),
        )
        .map_err(Into::into)
    }

    /// What the senior agent has to judge: everything, or what is new since the last decision.
    pub async fn _shown(&self, job: &Job, pull: &Pull) -> Result<Shown, PullError> {
        if let Some(hook) = self.shown_before.borrow().clone() {
            hook();
        }
        let older = if !pull.judged.is_empty() {
            pull.judged.as_str()
        } else {
            job.base_commit.as_str()
        };
        Ok(self
            .workspaces
            .shown(&job.id, older, &pull.head)
            .await?)
    }

    /// The decision of a senior agent. The first one has to say something about every comment of Copilot.
    pub fn read(
        &self,
        job_id: &str,
        result: &TurnResult,
    ) -> Result<Judgement, PullError> {
        let pull = self.get(job_id)?;
        let Some(pull) = pull else {
            return Ok(forms::read_judgement(result, None)?);
        };
        if !pull.judged.is_empty() {
            return Ok(forms::read_judgement(result, None)?);
        }
        let review = _review(&pull)?;
        let ids: Vec<i64> = review
            .map(|review| review.comments.into_iter().map(|comment| comment.id).collect())
            .unwrap_or_default();
        Ok(forms::read_judgement(result, Some(&ids))?)
    }

    pub fn _last_judgement(&self, job: &Job) -> Result<String, PullError> {
        let done = self
            .store
            .tasks(Some(&job.id), &[TaskState::Completed])?;
        let Some(last) = done
            .iter()
            .rev()
            .find(|task| task.contract.kind == TaskKind::Judge)
        else {
            return Err(NeedsPerson(
                "what the senior agent asked for before is lost".to_string(),
            )
            .into());
        };
        let text = self.result_text(&last.id);
        let found = match forms::read_judgement(&_answer(&text), None) {
            Ok(found) => found,
            Err(FormError(_)) => {
                return Err(NeedsPerson(
                    "what the senior agent asked for before is lost".to_string(),
                )
                .into());
            }
        };
        let mut lines = vec![found.reason];
        lines.extend(
            found
                .fixes
                .iter()
                .map(|fix| format!("- {}: {}", fix.title, fix.instructions)),
        );
        Ok(lines.join("\n"))
    }

    pub async fn _act_on_judgement(
        &self,
        job: &Job,
        pull: &mut Pull,
    ) -> Result<(), PullError> {
        if let Some(hook) = self.before_act_on_judgement.borrow().clone() {
            hook();
        }
        let task = self._ended(pull)?;
        self._look(job, pull, &[]).await?;
        let text = self.result_text(&task.id);
        let found = match self.read(&job.id, &_answer(&text)) {
            Ok(found) => found,
            Err(PullError::Form(error)) => {
                return Err(NeedsPerson(format!(
                    "the decision of {} is lost: {error}",
                    task.agent_id.as_deref().unwrap_or("None")
                ))
                .into());
            }
            Err(error) => return Err(error),
        };
        let signed = self.store.signature(&task.id)?;
        let by = match signed {
            Some(author) => author.name,
            None => task
                .agent_id
                .clone()
                .unwrap_or_else(|| "None".to_string()),
        };
        let review = if pull.judged.is_empty() {
            _review(pull)?
        } else {
            None
        };
        let comment_text = conventions::judgement(&by, &found, review.as_ref());
        let mark = format!("<!-- ai-council {} -->", task.id);
        if !self
            .github
            .commented(&pull.repository, pull.number.unwrap_or(0), &mark)
            .await?
        {
            self._still(pull)?;
            self.github
                .comment(
                    &pull.repository,
                    pull.number.unwrap_or(0),
                    &format!("{}\n\n{mark}", redact(&comment_text)),
                )
                .await?;
        }
        pull.rounds += 1;
        pull.judged = pull.head.clone();
        match found.decision.as_str() {
            "merge" => self.save(pull, Some(PullState::Merging), ""),
            "person" => Err(NeedsPerson(format!(
                "{}: {}",
                task.agent_id.as_deref().unwrap_or("None"),
                found.reason
            ))
            .into()),
            _ => {
                pull.again = found.decision == "show_fixes";
                let contract = self._corrections(job, pull, &found)?;
                self._continue_with(job, pull, PullState::Fixing, contract, "")
            }
        }
    }

    /// One task for all corrections, with the limits and the checks of the work before.
    pub fn _corrections(
        &self,
        job: &Job,
        pull: &Pull,
        found: &Judgement,
    ) -> Result<TaskContract, PullError> {
        let done: Vec<TaskContract> = self
            .store
            .tasks(Some(&job.id), &[TaskState::Completed])?
            .into_iter()
            .filter(|task| task.contract.writes())
            .map(|task| task.contract)
            .collect();
        let first = found
            .fixes
            .first()
            .map(|fix| fix.title.clone())
            .ok_or_else(|| PullError::Internal("no fixes".to_string()))?;
        let objective = if found.fixes.len() == 1 {
            first
        } else {
            format!(
                "Correct what the review of pull request {} found",
                py_option_i64(pull.number)
            )
        };
        let specification = found
            .fixes
            .iter()
            .enumerate()
            .map(|(index, fix)| {
                format!("{}. {}\n{}", index + 1, fix.title, fix.instructions)
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let permitted_paths = _distinct(
            done.iter()
                .flat_map(|contract| contract.permitted_paths.iter().cloned()),
        );
        let acceptance_paths = _distinct(
            done.iter()
                .flat_map(|contract| contract.acceptance_paths.iter().cloned()),
        );
        let validation: Vec<ValidationCommand> = _distinct(
            done.iter()
                .flat_map(|contract| contract.validation.iter().cloned()),
        );
        let risk = if done.iter().any(|contract| contract.risk == Level::High) {
            Level::High
        } else {
            Level::Medium
        };
        Ok(TaskContract {
            objective,
            specification,
            kind: TaskKind::Implement,
            change: Some(ChangeType::Fix),
            role: Role::JuniorDeveloper,
            agent: None,
            permitted_paths,
            acceptance_paths,
            validation,
            acceptance_criteria: Vec::new(),
            required_artifacts: Vec::new(),
            complexity: Level::Low,
            risk,
            data_policy: DataPolicy::Unset,
            deadline: None,
            budget: Budget::default(),
        })
    }

    pub fn _ended(&self, pull: &Pull) -> Result<Task, PullError> {
        let task = self
            .store
            .get(pull.task_id.as_deref().unwrap_or(""))?;
        if task.state != TaskState::Completed {
            return Err(NeedsPerson(format!(
                "“{}” was not finished: {}",
                task.contract.objective, task.reason
            ))
            .into());
        }
        Ok(task)
    }

    pub async fn _show_fixes(&self, job: &Job, pull: &mut Pull) -> Result<(), PullError> {
        self._ended(pull)?;
        let branch = pull.branch.clone();
        self._push(job, pull, &branch).await?;
        if pull.again {
            self._ask_senior(job, pull, "").await
        } else {
            self.save(pull, Some(PullState::Merging), "")
        }
    }

    // -- merging --------------------------------------------------------------------------------------

    pub async fn _merge(&self, job: &Job, pull: &mut Pull) -> Result<(), PullError> {
        let repository = pull.repository.clone();
        let number = pull.number.unwrap_or(0);
        let found = self.github.look(&repository, number).await?;
        if found.merged && found.head == pull.head {
            self._tidy_up(job, pull).await?;
            return Ok(());
        }
        if self._over(pull, Some(&found)).await? {
            return Ok(());
        }
        self._check(job, pull, &found, &[]).await?;
        if found.mergeable == Some(false) {
            return Err(NeedsPerson(format!("it conflicts with {}", pull.base)).into());
        }
        let (checks, failed) = self
            .github
            .checks(&pull.repository, &pull.head)
            .await?;
        if checks == Checks::Failed {
            return Err(NeedsPerson(format!(
                "checks on GitHub failed: {}",
                failed.join(", ")
            ))
            .into());
        }
        let waited = now() - pull.since;
        let early = checks == Checks::None
            && waited < self.settings.github.checks_appear_within;
        if checks == Checks::Running || early || found.mergeable.is_none() {
            if waited > self.settings.github.wait_for_checks {
                return Err(NeedsPerson(
                    "the checks on GitHub take too long".to_string(),
                )
                .into());
            }
            self._look_again(pull)?;
            return Ok(());
        }
        let people = self
            .github
            .objections(&pull.repository, number)
            .await?;
        if !people.is_empty() {
            return Err(NeedsPerson(format!(
                "{} asked for changes",
                people.join(", ")
            ))
            .into());
        }
        self._check_base(job, pull).await?;
        self._look(job, pull, &[]).await?;
        self._still(pull)?;
        let message = self._message(pull)?;
        self.github
            .merge(&pull.repository, number, &pull.head, &message)
            .await?;
        self._tidy_up(job, pull).await
    }

    fn _tidy_error(
        &self,
        error: WorkspaceError,
        failures: i64,
        branch: &str,
        note: &mut String,
    ) -> Result<(), PullError> {
        match &error {
            WorkspaceError::Source(_) => {
                *note = format!("the branch {branch} is still on GitHub: {error}");
                Ok(())
            }
            WorkspaceError::Git(_) | WorkspaceError::InTheWay(_) => {
                if failures < 2 {
                    Err(error.into())
                } else {
                    *note = format!("the branch {branch} is still on GitHub: {error}");
                    Ok(())
                }
            }
        }
    }

    /// Delete the merged branch, unless somebody went on working on it.
    pub async fn _tidy_up(&self, job: &Job, pull: &mut Pull) -> Result<(), PullError> {
        let source = Path::new(&job.source_repo);
        let branch = pull.branch.clone();
        let repository = pull.repository.clone();
        let head = pull.head.clone();
        let mut note = String::new();
        match remote::tip(source, &repository, &branch).await {
            Ok(there) => {
                if there == head {
                    let check_pull = pull.clone();
                    match remote::delete(
                        source,
                        &repository,
                        &branch,
                        &head,
                        || self._still(&check_pull),
                    )
                    .await
                    {
                        Ok(()) => {}
                        Err(RemoteError::Check(error)) => return Err(error),
                        Err(RemoteError::Workspace(error)) => {
                            self._tidy_error(
                                error,
                                pull.failures,
                                &branch,
                                &mut note,
                            )?;
                        }
                    }
                } else if !there.is_empty() {
                    note = format!(
                        "the branch {branch} is still on GitHub, because somebody pushed to it"
                    );
                }
            }
            Err(error) => {
                self._tidy_error(error, pull.failures, &branch, &mut note)?;
            }
        }
        self.save(pull, Some(PullState::Merged), &note)
    }

    pub fn _message(&self, pull: &Pull) -> Result<String, PullError> {
        let judges = self
            .store
            .tasks(Some(&pull.job_id), &[TaskState::Completed])?;
        let mut names: Vec<String> = Vec::new();
        for task in judges
            .iter()
            .filter(|task| task.contract.kind == TaskKind::Judge)
        {
            if let Some(signed) = self.store.signature(&task.id)? {
                let name = signed.to_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let mut lines = vec![pull.title.clone(), String::new()];
        lines.extend(
            names
                .iter()
                .map(|name| format!("Reviewed-by: {name}")),
        );
        Ok(redact(&lines.join("\n")))
    }
}

/// Whether the same may work later.
pub fn _temporary(error: &GitHubError) -> bool {
    match error.status {
        None => true,
        Some(status) => status == 429 || status >= 500,
    }
}

pub fn _answer(text: &str) -> TurnResult {
    TurnResult {
        outcome: Outcome::Ok,
        text: text.to_string(),
        structured: None,
        session_id: None,
        usage: Usage::default(),
        detail: String::new(),
        retry_at: None,
    }
}

/// Whether the job is not finished without it: no reviews and answers, and no research that a worker delegated,
/// because the worker went on with or without the result.
pub fn _required(task: &Task) -> bool {
    let contract = &task.contract;
    contract.writes()
        || (!INTERNAL.contains(&contract.kind)
            && !task
                .parent_id
                .as_deref()
                .is_some_and(|parent| !parent.is_empty()))
}

pub fn _review(pull: &Pull) -> Result<Option<Review>, PullError> {
    if pull.review.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_str(&pull.review)
        .map_err(|error| PullError::Internal(error.to_string()))?;
    let review = parse::<Review>(value)
        .map_err(|error| PullError::Internal(error.to_string()))?;
    Ok(Some(review))
}

pub fn _distinct<T: PartialEq + Clone>(
    values: impl IntoIterator<Item = T>,
) -> Vec<T> {
    let mut found: Vec<T> = Vec::new();
    for value in values {
        if !found.contains(&value) {
            found.push(value);
        }
    }
    found
}
