//! Python module: `orchestrator/office.py`.
//!
//! The office itself: gives tasks to agents, follows up on how turns ended, and wakes agents for messages.
//!
//! Which file owns which method of the Python class `Orchestrator`:
//!
//! - `__init__` -> mod.rs (`Orchestrator::new`)
//! - `run` -> run.rs
//! - `stop` -> run.rs
//! - `wake` -> mod.rs (instance method; module function `wake` also in mod.rs)
//! - `_listen` -> run.rs
//! - `_clean_up_after_a_crash` -> run.rs
//! - `_report` -> run.rs
//! - `_tidy_up` -> run.rs
//! - `_stay_awake` -> run.rs
//! - `_save_gauge` -> mod.rs
//! - `record_answer` -> mod.rs
//! - `_shut_down` -> run.rs
//! - `_cancel_all` -> run.rs
//! - `_sleep` -> run.rs
//! - `idle` -> mod.rs
//! - `tick` -> run.rs (job completion is handled by `follow_up` in followup.rs)
//! - `_move_pull_requests` -> run.rs
//! - `_for_job` -> run.rs
//! - `_create_reply_turns` -> mod.rs
//! - `_open_replies` -> mod.rs
//! - `_follow_up` -> followup.rs
//! - `_help` -> followup.rs
//! - `_note` -> mod.rs
//! - `_restarts` -> mod.rs
//! - `_drop` -> mod.rs
//! - `_finish_advice` -> followup.rs
//! - `_finish_rescue` -> followup.rs
//! - `_fixed` -> mod.rs
//! - `_mode` -> mod.rs
//! - `_advisers` -> mod.rs
//! - `_guard` -> followup.rs
//! - `_dispatch` -> run.rs
//! - `_choose` -> mod.rs
//! - `_candidates` -> mod.rs
//! - `_tried` -> mod.rs
//! - `_reviewers` -> mod.rs
//! - `_judges` -> mod.rs
//! - `_spread` -> mod.rs
//! - `_used` -> mod.rs
//! - `_may_see` -> mod.rs
//! - `_status` -> mod.rs
//! - `inference_gate` -> mod.rs
//! - `_stopped` -> mod.rs
//! - `_objection` -> mod.rs
//! - `_attempt` -> run.rs
//! - `_heartbeat` -> run.rs
//! - `_perform` -> run.rs
//! - `_workspace` -> run.rs (writable worktree refresh is `update_from_integration` in followup.rs)
//! - `_session` -> run.rs
//! - `_messages_for` -> run.rs
//! - `_prompt` -> run.rs
//! - `_change` -> run.rs
//! - `result_text` -> mod.rs
//! - `_route` -> followup.rs
//! - `_finish_plan` -> followup.rs
//! - `_finish_reply` -> followup.rs
//! - `_validate` -> followup.rs
//! - `_review_or_merge` -> followup.rs
//! - `_ask_reviewer` -> followup.rs
//! - `_without_review` -> followup.rs
//! - `_after_review` -> followup.rs
//! - `_advice` -> followup.rs
//! - `_peer_reviews` -> followup.rs
//! - `_remarks` -> followup.rs
//! - `_merge_anyway` -> followup.rs
//! - `_apply_verdict` -> followup.rs
//! - `_after_approval` -> followup.rs
//! - `_author` -> mod.rs
//! - `_merge` -> followup.rs
//! - `_complete` -> mod.rs
//! - `_give_up` -> mod.rs
//! - `_retry` -> mod.rs

pub mod followup;
pub mod replan;
pub mod reviews;
pub mod run;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::rc::Rc;

use rusqlite::ToSql;
use serde_json::json;
use tokio::sync::{Notify, Semaphore};

use crate::adapters::allowances::Allowances;
use crate::adapters::base::Adapter;
use crate::config::{OrderedMap, Settings};
use crate::conventions;
use crate::db::{Database, DbError, EventAt};
use crate::mailbox::agent_socket::AgentOffice;
use crate::mailbox::mailbox::{Decisions, Mailbox, MailboxError};
use crate::models::{
    now, AgentDef, Author, Budget, Gauge, Job, JobState, Level, Mode, Outcome, ReviewNeed, Role,
    Task, TaskContract, TaskKind, TaskState as S, HELP,
};
use crate::orchestrator::forms::FormError;
use crate::orchestrator::prompts::{self, Incomplete};
use crate::orchestrator::providers::{ProviderStatus, Providers};
use crate::orchestrator::pull_requests::{GitHubApi, PullError, PullOffice, PullRequests};
use crate::orchestrator::states;
use crate::orchestrator::store::{StoreError, TaskFields, TaskStore, MAX_REASON};
use crate::orchestrator::tidy::TidyError;
use crate::security::broker::{Answer, Gate as BrokerGate, Grant, OnAnswer};
use crate::security::policy::{judge, strictest, Reach, Verdict};
use crate::security::supplies::Supplies;
use crate::security::writing::{ApplyError, NotApplied};
use crate::validation::gate::{Gate, GateError, SupplyRunner};
use crate::validation::review::eligible_reviewers;
use crate::workspace::{GitError, WorkspaceError, Workspaces};

pub const KILL: &str = "kill";
pub const PAUSED: &str = "paused";
pub const PRESSURE: &str = "pressure";
pub const JUDGES: &[Role] = &[Role::SeniorReviewer, Role::Architect, Role::SeniorEngineer];
pub const PLANNERS: &[Role] = &[Role::Architect, Role::SeniorEngineer];
pub const ADVISERS: &[Role] = &[Role::SeniorEngineer, Role::Architect, Role::SeniorReviewer];
pub const STUCK: &[&str] = &["after ", "no progress"];
pub const WITHOUT_MEMORY: &[TaskKind] = &[
    TaskKind::Review,
    TaskKind::Plan,
    TaskKind::Advice,
    TaskKind::Rescue,
    TaskKind::Judge,
];
pub const MAX_STARTS: usize = 8;
pub const RESUME_VALIDATION: &str = "interrupted while VALIDATING";
pub const RESCUED: &str = "a senior agent wrote the change";
pub const KEEP_ANSWERS: f64 = 30.0 * 86400.0;
pub const MOVING: &[S] = &[
    S::Pending,
    S::Ready,
    S::Running,
    S::Validating,
    S::WaitingQuota,
    S::WaitingMessage,
];
pub const MISTAKE: &str = "internal error: ";

pub type AdapterMap = OrderedMap<Rc<dyn Adapter>>;
pub type AdapterFactory = Rc<dyn Fn(&Orchestrator) -> AdapterMap>;
pub type AttemptTasks = RefCell<HashMap<String, tokio::task::JoinHandle<()>>>;
pub type MergeLocks = RefCell<HashMap<String, Rc<tokio::sync::Mutex<()>>>>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("an orchestrator is already running for this installation")]
pub struct AlreadyRunning;

#[derive(Debug, thiserror::Error)]
pub enum OfficeError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error(transparent)]
    Pull(#[from] PullError),
    #[error(transparent)]
    Gate(#[from] GateError),
    #[error(transparent)]
    Tidy(#[from] TidyError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Form(#[from] FormError),
    #[error(transparent)]
    Incomplete(#[from] Incomplete),
    #[error(transparent)]
    NotApplied(#[from] NotApplied),
    #[error(transparent)]
    Apply(#[from] ApplyError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    AlreadyRunning(#[from] AlreadyRunning),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Invalid(String),
}

pub fn wake_socket(settings: &Settings) -> PathBuf {
    settings.root.join("state").join("wake.sock")
}

/// Tell a running orchestrator to look at the database now. False if none is running.
pub fn wake(settings: &Settings) -> bool {
    let socket = match UnixDatagram::unbound() {
        Ok(socket) => socket,
        Err(_) => return false,
    };
    socket.send_to(b"1", wake_socket(settings)).is_ok()
}

/// Whether an orchestrator is running, without waking it.
pub fn is_open(settings: &Settings) -> bool {
    let socket = match UnixDatagram::unbound() {
        Ok(socket) => socket,
        Err(_) => return false,
    };
    socket.connect(wake_socket(settings)).is_ok()
}

fn owner_token() -> String {
    let mut random = [0u8; 4];
    if getrandom::fill(&mut random).is_err() {
        random = [0; 4];
    }
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{hex}", std::process::id())
}

fn stopped_state(
    db: &Rc<Database>,
    providers: &Rc<Providers>,
    provider: &str,
    task_id: &str,
) -> Result<Option<String>, OfficeError> {
    if db.flag(KILL)?.is_some_and(|value| !value.is_empty()) {
        return Ok(Some("the office was stopped".to_string()));
    }
    if providers.status(provider)?.paused {
        return Ok(Some(format!("{provider} is paused")));
    }
    if TaskStore::new(Rc::clone(db)).get(task_id)?.state != S::Running {
        return Ok(Some("the task is not running any more".to_string()));
    }
    Ok(None)
}

fn used_for(
    settings: &Settings,
    db: &Rc<Database>,
    provider: &str,
) -> Result<f64, OfficeError> {
    let limit = settings
        .providers
        .get(provider)
        .and_then(|config| config.max_per_day);
    let since = now() - 86400.0;
    let count = db
        .value::<i64>(
            "SELECT count(*) FROM attempts WHERE provider = ? AND started_at > ?",
            &[&provider, &since],
        )?
        .unwrap_or(0);
    let ours = match limit {
        Some(limit) if limit != 0 => count as f64 / limit as f64,
        _ => 0.0,
    };
    let known = Allowances::new(Rc::clone(db)).known(provider)?;
    Ok(known
        .iter()
        .map(|allowance| allowance.used)
        .fold(ours, f64::max))
}

fn spread_for(
    settings: &Settings,
    db: &Rc<Database>,
    mut agents: Vec<AgentDef>,
) -> Result<Vec<AgentDef>, OfficeError> {
    let mut used: HashMap<String, f64> = HashMap::new();
    for agent in &agents {
        if !used.contains_key(&agent.provider) {
            let value = used_for(settings, db, &agent.provider)?;
            used.insert(agent.provider.clone(), value);
        }
    }
    agents.sort_by(|a, b| {
        let left = used.get(&a.provider).copied().unwrap_or(0.0);
        let right = used.get(&b.provider).copied().unwrap_or(0.0);
        left.partial_cmp(&right).unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(agents)
}

fn judges_for(
    settings: &Settings,
    db: &Rc<Database>,
    adapters: &AdapterMap,
    job: &Job,
) -> Result<Vec<AgentDef>, OfficeError> {
    let mut parts = vec![job.data_policy];
    parts.extend(TaskStore::new(Rc::clone(db)).policies(&job.id)?);
    let policy = strictest(&parts);
    let allowed = judge(Reach::External, policy, job).allowed;
    let staff = settings.staff();
    let mut found: Vec<AgentDef> = staff
        .values()
        .filter(|agent| {
            JUDGES.contains(&agent.role)
                && adapters.contains_key(&agent.provider)
                && settings.reach(&agent.id) == Reach::External
                && allowed
        })
        .cloned()
        .collect();
    found.sort_by_key(|agent| {
        let order = JUDGES
            .iter()
            .position(|role| *role == agent.role)
            .expect("judge role");
        (order, agent.id.clone())
    });
    spread_for(settings, db, found)
}

fn result_text_from(
    db: &Rc<Database>,
    gate: &Gate,
    task_id: &str,
) -> Result<String, OfficeError> {
    let row = db.one(
        "SELECT id FROM attempts WHERE task_id = ? AND outcome = 'ok' ORDER BY number DESC LIMIT 1",
        &[&task_id],
    )?;
    let Some(row) = row else {
        return Ok(String::new());
    };
    let attempt_id: String = row.get("id");
    let task = TaskStore::new(Rc::clone(db)).get(task_id)?;
    let path = gate.folder(&task, &attempt_id).join("result.md");
    match fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(_) => Ok(String::new()),
    }
}

/// The orchestrated office: state and decisions, with replaceable adapters for tests.
pub struct Orchestrator {
    pub settings: Rc<Settings>,
    pub db: Rc<Database>,
    pub store: TaskStore,
    pub mailbox: Mailbox,
    pub decisions: Decisions,
    pub providers: Rc<Providers>,
    pub workspaces: Rc<Workspaces>,
    pub builds: Rc<Semaphore>,
    pub supplies: Rc<Supplies>,
    pub gate: Rc<Gate>,
    pub agent_office: RefCell<AgentOffice>,
    pub adapters: Rc<RefCell<AdapterMap>>,
    pub pulls: PullRequests,
    pub owner: String,
    /// by task id
    pub attempts: AttemptTasks,
    /// merges and pull requests, by task or job id
    pub following: AttemptTasks,
    pub merging: MergeLocks,
    pub wake_notify: Rc<Notify>,
    pub stopping: Cell<bool>,
    pub pressure: RefCell<Option<String>>,
    /// Test seams for module-level functions and the clock.
    pub now_fn: RefCell<Rc<dyn Fn() -> f64>>,
    pub pressure_fn: RefCell<Rc<dyn Fn(&crate::config::Concurrency, &std::path::Path) -> std::io::Result<Option<String>>>>,
    pub on_mains_fn: RefCell<Rc<dyn Fn() -> std::io::Result<bool>>>,
    pub awake_fn: RefCell<Rc<dyn Fn() -> crate::orchestrator::awake::Awake>>,
    pub complete_hook: RefCell<Option<Rc<dyn Fn(&str) -> Result<(), OfficeError>>>>,
    /// When set, an abruptly dropped `run` leaves running attempts and state as they are (a crash in tests).
    pub skip_shutdown: Cell<bool>,
    pub apply_verdict_hook: RefCell<Option<Rc<dyn Fn(&Orchestrator) -> Result<(), OfficeError>>>>,
    pub author_fn: RefCell<Option<Rc<dyn Fn(Option<&str>) -> Option<Author>>>>,
    pub result_text_hook: RefCell<Option<Rc<dyn Fn(&str) -> Result<String, OfficeError>>>>,
    pub merge_conflict_once: RefCell<Option<Vec<String>>>,
    /// Cancellation tokens for running attempts and follow-up steps.
    pub attempt_tokens: RefCell<HashMap<String, tokio_util::sync::CancellationToken>>,
    pub following_tokens: RefCell<HashMap<String, tokio_util::sync::CancellationToken>>,
}

impl Orchestrator {
    pub fn new<F>(
        settings: Rc<Settings>,
        db: Rc<Database>,
        make_adapters: F,
    ) -> Rc<Orchestrator>
    where
        F: FnOnce(&Orchestrator) -> AdapterMap,
    {
        Self::new_with_workspaces(settings, db, None, None, make_adapters)
    }

    /// The same, with the limits of `Workspaces` that tests may lower.
    pub fn new_with_workspaces<F>(
        settings: Rc<Settings>,
        db: Rc<Database>,
        max_file_size: Option<i64>,
        searched: Option<i64>,
        make_adapters: F,
    ) -> Rc<Orchestrator>
    where
        F: FnOnce(&Orchestrator) -> AdapterMap,
    {
        Self::new_with_github(settings, db, max_file_size, searched, None, make_adapters)
    }

    pub fn new_with_github<F>(
        settings: Rc<Settings>,
        db: Rc<Database>,
        max_file_size: Option<i64>,
        searched: Option<i64>,
        github: Option<Rc<dyn GitHubApi>>,
        make_adapters: F,
    ) -> Rc<Orchestrator>
    where
        F: FnOnce(&Orchestrator) -> AdapterMap,
    {
        for folder in [
            settings.run_dir(),
            settings.homes(),
            settings.worktrees(),
            settings.artifacts(),
        ] {
            fs::create_dir_all(&folder).expect("create office folder");
        }

        let store = TaskStore::new(Rc::clone(&db));
        let mailbox_settings = Rc::clone(&settings);
        let mailbox = Mailbox::new(
            Rc::clone(&db),
            TaskStore::new(Rc::clone(&db)),
            settings.staff(),
            move |agent_id: &str| mailbox_settings.reach(agent_id),
        );
        let decisions = Decisions::new(Rc::clone(&db), TaskStore::new(Rc::clone(&db)));
        let providers = Rc::new(Providers::new(Rc::clone(&db)));
        let mut workspace_tree = Workspaces::new(settings.worktrees());
        if let Some(limit) = max_file_size {
            workspace_tree.max_file_size = limit;
        }
        if let Some(limit) = searched {
            workspace_tree.searched = limit;
        }
        let workspaces = Rc::new(workspace_tree);
        let builds = Rc::new(Semaphore::new(settings.concurrency.builds.max(0) as usize));
        let supplies = Rc::new(Supplies::new(&settings, None, None));
        let runner: Rc<dyn SupplyRunner> = supplies.clone();
        let gate = Rc::new(Gate::new(
            Rc::clone(&workspaces),
            settings.artifacts(),
            Rc::clone(&builds),
            settings.sandbox.clone(),
            runner,
            None,
        ));

        let wake_notify = Rc::new(Notify::new());
        let wake_signal = Rc::clone(&wake_notify);
        let agent_reach_settings = Rc::clone(&settings);
        let agent_office = AgentOffice::new(
            TaskStore::new(Rc::clone(&db)),
            Mailbox::new(
                Rc::clone(&db),
                TaskStore::new(Rc::clone(&db)),
                settings.staff(),
                {
                    let settings = Rc::clone(&settings);
                    move |agent_id: &str| settings.reach(agent_id)
                },
            ),
            Decisions::new(Rc::clone(&db), TaskStore::new(Rc::clone(&db))),
            move |agent_id: &str| agent_reach_settings.reach(agent_id),
            settings.timing.message_wait,
        )
        .with_wake(move || {
            wake_signal.notify_one();
        });

        let adapters: Rc<RefCell<AdapterMap>> = Rc::new(RefCell::new(OrderedMap::new()));

        let pull_settings = Rc::clone(&settings);
        let pull_db = Rc::clone(&db);
        let pull_adapters = Rc::clone(&adapters);
        let seniors = move |job: &Job| {
            let adapters = pull_adapters.borrow();
            match judges_for(&pull_settings, &pull_db, &adapters, job) {
                Ok(found) => found,
                Err(error) => {
                    log::error!("selecting judges: {error}");
                    Vec::new()
                }
            }
        };
        let result_db = Rc::clone(&db);
        let result_gate = Rc::clone(&gate);
        let result = move |task_id: &str| match result_text_from(&result_db, &result_gate, task_id) {
            Ok(text) => text,
            Err(error) => {
                log::error!("reading the result of {task_id}: {error}");
                String::new()
            }
        };
        let mut pulls = PullRequests::new(
            Rc::clone(&settings),
            TaskStore::new(Rc::clone(&db)),
            Decisions::new(Rc::clone(&db), TaskStore::new(Rc::clone(&db))),
            Rc::clone(&workspaces),
            crate::github::GitHub::default(),
            seniors,
            result,
        );
        if let Some(github) = github {
            pulls.github = github;
        }

        let office = Rc::new(Orchestrator {
            settings,
            db,
            store,
            mailbox,
            decisions,
            providers,
            workspaces,
            builds,
            supplies,
            gate,
            agent_office: RefCell::new(agent_office),
            adapters: Rc::clone(&adapters),
            pulls,
            owner: owner_token(),
            attempts: RefCell::new(HashMap::new()),
            following: RefCell::new(HashMap::new()),
            merging: RefCell::new(HashMap::new()),
            wake_notify,
            stopping: Cell::new(false),
            pressure: RefCell::new(None),
            now_fn: RefCell::new(Rc::new(now)),
            pressure_fn: RefCell::new(Rc::new(crate::orchestrator::resources::pressure)),
            on_mains_fn: RefCell::new(Rc::new(|| {
                crate::orchestrator::awake::on_mains(std::path::Path::new("/sys/class/power_supply"))
            })),
            awake_fn: RefCell::new(Rc::new(crate::orchestrator::awake::Awake::new)),
            complete_hook: RefCell::new(None),
            skip_shutdown: Cell::new(false),
            apply_verdict_hook: RefCell::new(None),
            author_fn: RefCell::new(None),
            result_text_hook: RefCell::new(None),
            merge_conflict_once: RefCell::new(None),
            attempt_tokens: RefCell::new(HashMap::new()),
            following_tokens: RefCell::new(HashMap::new()),
        });
        let made = make_adapters(&office);
        *adapters.borrow_mut() = made;
        office
    }

    pub fn set_adapters(&self, adapters: AdapterMap) {
        *self.adapters.borrow_mut() = adapters;
    }

    pub fn wake(&self) {
        self.wake_notify.notify_one();
    }

    pub fn office_now(&self) -> f64 {
        let now = self.now_fn.borrow();
        now()
    }

    pub fn idle(&self) -> Result<bool, OfficeError> {
        if !self.attempts.borrow().is_empty()
            || !self.following.borrow().is_empty()
            || self.pulls.moving()?
        {
            return Ok(false);
        }
        let active: HashSet<String> = self
            .store
            .jobs()?
            .into_iter()
            .filter(|job| job.state == JobState::Active)
            .map(|job| job.id)
            .collect();
        for task in self.store.tasks(None, MOVING)? {
            if active.contains(&task.job_id) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // -- gauges and answers ----------------------------------------------------------------------------

    pub fn save_gauge(&self, provider: &str, gauge: &Gauge) -> Result<(), DbError> {
        self.db.tx(|| -> Result<(), DbError> {
            let updated_at = now();
            let params: [&dyn ToSql; 7] = [
                &provider,
                &gauge.limit,
                &gauge.in_flight,
                &gauge.waiting,
                &gauge.speed,
                &gauge.normal_speed,
                &updated_at,
            ];
            self.db.execute(
                "INSERT OR REPLACE INTO gauges (provider, \"limit\", in_flight, waiting, speed, normal_speed, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                &params,
            )?;
            Ok(())
        })
    }

    /// Called by the broker after every complete answer.
    pub fn record_answer(&self, provider: &str) -> OnAnswer {
        let db = Rc::clone(&self.db);
        let provider = provider.to_string();
        Rc::new(move |grant: &Grant, answer: &Answer| {
            let at = now();
            let input_tokens = answer.usage.input_tokens;
            let output_tokens = answer.usage.output_tokens;
            let values: [(&str, &dyn ToSql); 9] = [
                ("at", &at),
                ("provider", &provider),
                ("attempt_id", &grant.attempt_id),
                ("seconds", &answer.seconds),
                ("first_token", &answer.first_token),
                ("speed", &answer.speed),
                ("in_flight", &answer.in_flight),
                ("input_tokens", &input_tokens),
                ("output_tokens", &output_tokens),
            ];
            if let Err(error) = db.insert("answers", &values) {
                log::error!("saving an answer of {provider}: {error}");
            }
        })
    }

    // -- reply turns -----------------------------------------------------------------------------------

    pub fn create_reply_turns(&self) -> Result<(), OfficeError> {
        let timing = &self.settings.timing;
        let opened: HashSet<(String, String)> = self
            .open_replies()?
            .into_iter()
            .map(|task| {
                (
                    task.contract.agent.clone().unwrap_or_default(),
                    task.job_id.clone(),
                )
            })
            .collect();
        let staff = self.settings.staff();
        for turn in self
            .mailbox
            .pending_turns(timing.premium_batch_window, timing.premium_batch_size)?
        {
            if turn.due_at > now() || opened.contains(&(turn.agent_id.clone(), turn.job_id.clone())) {
                continue;
            }
            let first = &turn.messages[0];
            let parent = self.store.get(&first.task_id)?;
            let agent = staff
                .get(&turn.agent_id)
                .ok_or_else(|| OfficeError::Invalid(format!("unknown agent {}", turn.agent_id)))?;
            let contract = TaskContract {
                objective: format!("Answer the messages to {}", agent.id),
                specification: String::new(),
                kind: TaskKind::Reply,
                change: None,
                role: agent.role,
                agent: Some(agent.id.clone()),
                permitted_paths: vec!["**".to_string()],
                acceptance_paths: Vec::new(),
                validation: Vec::new(),
                acceptance_criteria: Vec::new(),
                required_artifacts: Vec::new(),
                complexity: Level::Low,
                risk: Level::Low,
                data_policy: parent.contract.data_policy,
                deadline: None,
                budget: Budget {
                    max_attempts: 2,
                    turn_timeout: 600,
                    ..parent.contract.budget.clone()
                },
            };
            self.store.internal(
                &parent.id,
                &contract,
                &format!("reply:{}", first.id),
                None,
            )?;
        }
        Ok(())
    }

    pub fn open_replies(&self) -> Result<Vec<Task>, OfficeError> {
        let open: Vec<S> = S::ALL
            .iter()
            .copied()
            .filter(|state| !states::TERMINAL.contains(state) && *state != S::NeedsHelp)
            .collect();
        Ok(self
            .store
            .tasks(None, &open)?
            .into_iter()
            .filter(|task| task.contract.kind == TaskKind::Reply)
            .collect())
    }

    // -- notes and helpers -----------------------------------------------------------------------------

    /// Write down for the person what the office did on its own (`ALONE`).
    pub fn note(
        &self,
        kind: &str,
        task: &Task,
        text: &str,
        agent: Option<&str>,
    ) -> Result<(), OfficeError> {
        let said = prompts::shorten(text, MAX_REASON);
        self.db.event(
            kind,
            EventAt {
                job: Some(task.job_id.clone()),
                task: Some(task.id.clone()),
                agent: agent.map(str::to_string),
            },
            json!({"text": said, "on": task.contract.kind}),
        )?;
        Ok(())
    }

    /// A plan that became an ordinary task is counted anew.
    pub fn restarts(&self, task: &Task) -> Result<i64, OfficeError> {
        let count = "SELECT count(*) FROM events WHERE task_id = ? AND kind = 'task.restarted'";
        Ok(self
            .db
            .value::<i64>(
                &format!("{count} AND json_extract(data, '$.on') = ?"),
                &[&task.id, &task.contract.kind.as_str()],
            )?
            .unwrap_or(0))
    }

    /// Close what came to nothing, so that nobody waits for it.
    pub fn drop_tasks(&self, tasks: &[Task]) -> Result<(), OfficeError> {
        for task in tasks {
            if task.state == S::NeedsHelp {
                self.store.transition(
                    &task.id,
                    S::Cancelled,
                    &format!("it goes on without this: {}", task.reason),
                    TaskFields::default(),
                )?;
            }
        }
        Ok(())
    }

    /// The checks of a task that come from the person. In a job with a plan, the others are those of the planner.
    pub fn fixed(&self, task: &Task) -> Result<Vec<String>, OfficeError> {
        let plans: Vec<Task> = self
            .store
            .tasks(Some(&task.job_id), &[])?
            .into_iter()
            .filter(|found| found.contract.kind == TaskKind::Plan)
            .collect();
        let own: HashSet<String> = if plans.is_empty() {
            task.contract
                .validation
                .iter()
                .map(|command| command.run.clone())
                .collect()
        } else {
            plans
                .iter()
                .flat_map(|plan| plan.contract.validation.iter().map(|command| command.run.clone()))
                .collect()
        };
        Ok(task
            .contract
            .validation
            .iter()
            .filter(|command| own.contains(&command.run))
            .map(|command| command.run.clone())
            .collect())
    }

    pub fn mode(&self, job_id: &str) -> Result<Mode, OfficeError> {
        let job = self.store.job(job_id)?;
        Ok(self
            .settings
            .modes
            .get(&job.mode)
            .cloned()
            .unwrap_or_default())
    }

    /// Senior agents that may see the task and are not the same model as the one that is stuck.
    pub fn advisers(&self, task: &Task) -> Result<Vec<AgentDef>, OfficeError> {
        let staff = self.settings.staff();
        let stuck = staff.get(task.agent_id.as_deref().unwrap_or(""));
        let adapter_names: HashSet<String> = self.adapters.borrow().keys().cloned().collect();
        let mut found = Vec::new();
        for agent in staff.values() {
            if !ADVISERS.contains(&agent.role)
                || !adapter_names.contains(&agent.provider)
                || stuck.as_ref().is_some_and(|stuck| {
                    (agent.provider.as_str(), agent.model.as_str())
                        == (stuck.provider.as_str(), stuck.model.as_str())
                })
            {
                continue;
            }
            if self.may_see(agent, task)?.allowed {
                found.push(agent.clone());
            }
        }
        found.sort_by_key(|agent| {
            let order = ADVISERS
                .iter()
                .position(|role| *role == agent.role)
                .expect("adviser role");
            (order, agent.id.clone())
        });
        Ok(found)
    }

    // -- choosing an agent -----------------------------------------------------------------------------

    pub fn choose(
        &self,
        task: &Task,
        busy: &HashSet<String>,
        turns: &HashMap<String, i64>,
    ) -> Result<Option<AgentDef>, OfficeError> {
        let contract = &task.contract;
        let agents = self.settings.staff();
        let adapter_names: HashSet<String> = self.adapters.borrow().keys().cloned().collect();
        let suitable: Vec<AgentDef> = self
            .candidates(task)?
            .into_iter()
            .filter(|agent| {
                adapter_names.contains(&agent.provider)
                    && (agent.can_write || !contract.writes())
            })
            .collect();
        if suitable.is_empty() {
            let who = task
                .agent_id
                .as_deref()
                .filter(|name| !name.is_empty())
                .or_else(|| contract.agent.as_deref().filter(|name| !name.is_empty()))
                .map(str::to_string)
                .unwrap_or_else(|| contract.role.as_str().to_string());
            self.store.transition(
                &task.id,
                S::NeedsHelp,
                &format!("no available agent for {who}"),
                TaskFields::default(),
            )?;
            return Ok(None);
        }
        let mut verdicts: HashMap<String, Verdict> = HashMap::new();
        for agent in &suitable {
            verdicts.insert(agent.id.clone(), self.may_see(agent, task)?);
        }
        let permitted: Vec<AgentDef> = suitable
            .iter()
            .filter(|agent| {
                verdicts
                    .get(&agent.id)
                    .is_some_and(|verdict| verdict.allowed)
            })
            .cloned()
            .collect();
        if permitted.is_empty() {
            let reason = verdicts
                .get(&suitable[0].id)
                .map(|verdict| verdict.reason.clone())
                .unwrap_or_default();
            self.store.transition(
                &task.id,
                S::NeedsHelp,
                &format!("data policy: {reason}"),
                TaskFields::default(),
            )?;
            return Ok(None);
        }
        let mut names: Vec<String> = Vec::new();
        for agent in &permitted {
            if !names.contains(&agent.provider) {
                names.push(agent.provider.clone());
            }
        }
        let mut status: HashMap<String, ProviderStatus> = HashMap::new();
        for name in &names {
            status.insert(name.clone(), self.status(name)?);
        }
        let reachable: Vec<AgentDef> = permitted
            .into_iter()
            .filter(|agent| {
                status
                    .get(&agent.provider)
                    .is_some_and(|status| status.available())
            })
            .collect();
        if reachable.is_empty() {
            let waiting: Vec<&ProviderStatus> = status
                .values()
                .filter(|status| !status.paused)
                .collect();
            if let Some(first) = waiting
                .iter()
                .copied()
                .min_by(|left, right| {
                    left.down_until
                        .partial_cmp(&right.down_until)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            {
                let known = if first.reset_known {
                    "resets"
                } else {
                    "next try, reset time unknown"
                };
                self.store.transition(
                    &task.id,
                    S::WaitingQuota,
                    &format!("{}: {} ({known})", first.name, first.detail),
                    TaskFields {
                        not_before: Some(first.down_until),
                        ..Default::default()
                    },
                )?;
            }
            return Ok(None);
        }
        let open: Vec<AgentDef> = {
            let adapters = self.adapters.borrow();
            reachable
                .into_iter()
                .filter(|agent| {
                    let used = turns.get(&agent.provider).copied().unwrap_or(0);
                    let capacity = adapters
                        .get(&agent.provider)
                        .map(|adapter| adapter.capacity() as i64)
                        .unwrap_or(0);
                    used < capacity
                })
                .collect()
        };
        let free: Vec<AgentDef> = open
            .iter()
            .filter(|agent| !busy.contains(&agent.id))
            .cloned()
            .collect();
        let asked = task
            .agent_id
            .as_deref()
            .is_some_and(|name| !name.is_empty())
            || contract
                .agent
                .as_deref()
                .is_some_and(|name| !name.is_empty());
        if !free.is_empty() || asked {
            return Ok(free.into_iter().next());
        }
        for agent in &open {
            if let Some(copy) = agents.copy_of(agent, busy) {
                return Ok(Some(copy));
            }
        }
        Ok(None)
    }

    /// Who could do the task, best first.
    pub fn candidates(&self, task: &Task) -> Result<Vec<AgentDef>, OfficeError> {
        let contract = &task.contract;
        let staff = self.settings.staff();
        if let Some(name) = task
            .agent_id
            .as_deref()
            .filter(|name| !name.is_empty())
            .or_else(|| contract.agent.as_deref().filter(|name| !name.is_empty()))
        {
            return Ok(staff.get(name).into_iter().collect());
        }
        if let Some(parent_id) = task.parent_id.as_deref().filter(|id| !id.is_empty()) {
            if HELP.contains(&contract.kind) {
                let stuck = self.store.get(parent_id)?;
                let mut all = vec![task.clone()];
                for kind in HELP {
                    all.extend(self.store.children(&stuck.id, *kind)?);
                }
                let asked = self.tried(&all)?;
                let mut found = self.spread(self.advisers(&stuck)?)?;
                found.sort_by_key(|agent| asked.get(&agent.id).copied().unwrap_or(0));
                return Ok(found);
            }
            if contract.kind == TaskKind::Review {
                let need = if contract.risk == Level::High {
                    ReviewNeed::Premium
                } else {
                    ReviewNeed::Peer
                };
                let tried = self.tried(std::slice::from_ref(task))?;
                let subject = self.store.get(parent_id)?;
                let mut found = self.reviewers(&subject, need)?;
                found.sort_by_key(|agent| tried.get(&agent.id).copied().unwrap_or(0));
                return Ok(found);
            }
        }
        if contract.kind == TaskKind::Judge {
            return self.judges(&self.store.job(&task.job_id)?);
        }
        let tried = self.tried(std::slice::from_ref(task))?;
        if contract.kind == TaskKind::Plan {
            let roles = PLANNERS;
            let adapter_names: HashSet<String> = self.adapters.borrow().keys().cloned().collect();
            let mut seniors = Vec::new();
            for agent in staff.values() {
                if roles.contains(&agent.role)
                    && adapter_names.contains(&agent.provider)
                    && self.may_see(agent, task)?.allowed
                {
                    seniors.push(agent.clone());
                }
            }
            if !seniors.is_empty() {
                seniors.sort_by_key(|agent| {
                    let tried = tried.get(&agent.id).copied().unwrap_or(0);
                    let order = roles
                        .iter()
                        .position(|role| *role == agent.role)
                        .expect("planner role");
                    (tried, order, agent.id.clone())
                });
                return Ok(seniors);
            }
        }
        let role = if contract.kind == TaskKind::Plan {
            Role::JuniorExplorer
        } else {
            contract.role
        };
        let mut found: Vec<AgentDef> = staff
            .values()
            .filter(|agent| agent.role == role)
            .cloned()
            .collect();
        found.sort_by_key(|agent| {
            let tried = tried.get(&agent.id).copied().unwrap_or(0);
            (tried, if agent.elastic { 1 } else { 0 }, agent.id.clone())
        });
        Ok(found)
    }

    /// How many turns each agent already had in these tasks.
    pub fn tried(&self, tasks: &[Task]) -> Result<HashMap<String, usize>, OfficeError> {
        if tasks.is_empty() {
            return Ok(HashMap::new());
        }
        let marks = vec!["?"; tasks.len()].join(", ");
        let sql = format!("SELECT agent_id FROM attempts WHERE task_id IN ({marks})");
        let ids: Vec<&str> = tasks.iter().map(|task| task.id.as_str()).collect();
        let params: Vec<&dyn ToSql> = ids.iter().map(|id| -> &dyn ToSql { id }).collect();
        let mut counts = HashMap::new();
        for row in self.db.all(&sql, &params)? {
            let agent: String = row.get("agent_id");
            *counts.entry(agent).or_insert(0usize) += 1;
        }
        Ok(counts)
    }

    /// Who may review the change of a task, best first. Nobody reviews what the same model wrote as a rescue.
    pub fn reviewers(
        &self,
        task: &Task,
        need: ReviewNeed,
    ) -> Result<Vec<AgentDef>, OfficeError> {
        let staff = self.settings.staff();
        let Some(author_id) = task.agent_id.as_deref() else {
            return Ok(Vec::new());
        };
        let Some(author) = staff.get(author_id) else {
            return Ok(Vec::new());
        };
        let mut models: HashSet<(String, String)> = HashSet::new();
        for rescue in self.store.children(&task.id, TaskKind::Rescue)? {
            if rescue.state != S::Completed {
                continue;
            }
            if let Some(rescuer) = rescue
                .agent_id
                .as_deref()
                .and_then(|agent_id| staff.get(agent_id))
            {
                models.insert((rescuer.provider.clone(), rescuer.model.clone()));
            }
        }
        let found = eligible_reviewers(
            need,
            &author,
            staff.values(),
            |agent_id| self.settings.reach(agent_id),
        );
        let adapter_names: HashSet<String> = self.adapters.borrow().keys().cloned().collect();
        let mut allowed = Vec::new();
        for agent in found {
            let same_model = models.contains(&(agent.provider.clone(), agent.model.clone()));
            if !adapter_names.contains(&agent.provider)
                || !self.may_see(&agent, task)?.allowed
                || (need != ReviewNeed::Peer && same_model)
            {
                continue;
            }
            allowed.push(agent);
        }
        self.spread(allowed)
    }

    /// The senior agents that may decide about the pull request of a job, best first.
    pub fn judges(&self, job: &Job) -> Result<Vec<AgentDef>, OfficeError> {
        let adapters = self.adapters.borrow();
        judges_for(&self.settings, &self.db, &adapters, job)
    }

    /// The least used subscription first; otherwise the order stays.
    pub fn spread(&self, agents: Vec<AgentDef>) -> Result<Vec<AgentDef>, OfficeError> {
        spread_for(&self.settings, &self.db, agents)
    }

    /// The part of a subscription that is used up, by its own numbers or by our daily limit.
    pub fn used(&self, provider: &str) -> Result<f64, OfficeError> {
        used_for(&self.settings, &self.db, provider)
    }

    /// Agents outside also get to see files of the job, so no part of it may forbid that.
    pub fn may_see(&self, agent: &AgentDef, task: &Task) -> Result<Verdict, OfficeError> {
        let job = self.store.job(&task.job_id)?;
        let mut policy = task.contract.data_policy;
        let reach = self.settings.reach(&agent.id);
        if reach == Reach::External {
            let mut parts = vec![policy];
            parts.extend(self.store.policies(&job.id)?);
            policy = strictest(&parts);
        }
        Ok(judge(reach, policy, &job))
    }

    /// Whether a provider can be used, which includes our own daily limit for subscriptions.
    pub fn status(&self, provider: &str) -> Result<ProviderStatus, OfficeError> {
        let status = self.providers.status(provider)?;
        let Some(limit) = self
            .settings
            .providers
            .get(provider)
            .and_then(|config| config.max_per_day)
        else {
            return Ok(status);
        };
        if !status.available() {
            return Ok(status);
        }
        let since = now() - 86400.0;
        let used = self.db.all(
            "SELECT started_at FROM attempts WHERE provider = ? AND started_at > ? ORDER BY started_at DESC LIMIT ?",
            &[&provider, &since, &limit],
        )?;
        if used.len() < limit as usize {
            return Ok(status);
        }
        let detail = format!("our own limit of {limit} turns in 24 hours is reached");
        let last: f64 = used.last().expect("limit is at least one").get(0);
        Ok(self
            .providers
            .failed(provider, Outcome::Quota, &detail, Some(last + 86400.0))?)
    }

    /// Checked by the broker before every single request.
    pub fn inference_gate(&self, provider: &str) -> BrokerGate {
        let db = Rc::clone(&self.db);
        let providers = Rc::clone(&self.providers);
        let provider = provider.to_string();
        Rc::new(move |grant: &Grant| {
            match stopped_state(&db, &providers, &provider, &grant.task_id) {
                Ok(reason) => reason,
                Err(error) => {
                    log::error!("checking whether {provider} may run: {error}");
                    Some("it could not be checked whether the task may go on".to_string())
                }
            }
        })
    }

    pub fn stopped(
        &self,
        provider: &str,
        task_id: &str,
    ) -> Result<Option<String>, OfficeError> {
        stopped_state(&self.db, &self.providers, provider, task_id)
    }

    /// Checked before every call of a consultation, because a stricter part can be added to the job meanwhile.
    pub fn objection(
        &self,
        agent: &AgentDef,
        task: &Task,
    ) -> Result<Option<String>, OfficeError> {
        let allowed = self.may_see(agent, task)?;
        if let Some(reason) = self.stopped(&agent.provider, &task.id)? {
            return Ok(Some(reason));
        }
        Ok(if allowed.allowed {
            None
        } else {
            Some(allowed.reason)
        })
    }

    pub fn result_text(&self, task_id: &str) -> Result<String, OfficeError> {
        if let Some(hook) = self.result_text_hook.borrow().as_ref() {
            return hook(task_id);
        }
        result_text_from(&self.db, &self.gate, task_id)
    }

    /// How an agent appears in git, or None if the job may not name agents. Copies sign as the original.
    pub fn author(&self, job: &Job, agent_id: Option<&str>) -> Option<Author> {
        if let Some(override_fn) = self.author_fn.borrow().clone() {
            return override_fn(agent_id);
        }
        let staff = self.settings.staff();
        let agent = staff.original(agent_id.unwrap_or(""))?;
        if job.github {
            Some(conventions::author(agent))
        } else {
            None
        }
    }

    /// `signed` is kept as it is now, because the agent can be another one after a restart.
    pub fn complete(
        &self,
        task_id: &str,
        reason: &str,
        signed: Option<&Author>,
    ) -> Result<(), OfficeError> {
        let hook = self.complete_hook.borrow().clone();
        if let Some(hook) = hook {
            hook(task_id)?;
        }
        self.db.tx(|| -> Result<(), OfficeError> {
            if self.store.get(task_id)?.state == S::Running {
                self.store
                    .transition(task_id, S::Validating, "", TaskFields::default())?;
            }
            let task =
                self.store
                    .transition(task_id, S::Completed, reason, TaskFields::default())?;
            if let Some(signed) = signed {
                self.db.event(
                    "task.signed",
                    EventAt {
                        job: Some(task.job_id.clone()),
                        task: Some(task_id.to_string()),
                        agent: task.agent_id.clone(),
                    },
                    json!({"name": signed.name, "email": signed.email}),
                )?;
            }
            Ok(())
        })
    }

    /// Stop trying. A person or a senior agent has to look at the task.
    pub fn give_up(&self, task_id: &str, reason: &str) -> Result<(), OfficeError> {
        if !states::TERMINAL.contains(&self.store.get(task_id)?.state) {
            self.store.transition(
                task_id,
                S::NeedsHelp,
                reason,
                TaskFields::default(),
            )?;
        }
        Ok(())
    }

    pub fn retry(
        &self,
        task_id: &str,
        reason: &str,
        backoff: bool,
    ) -> Result<(), OfficeError> {
        let task = self.store.get(task_id)?;
        if states::TERMINAL.contains(&task.state) {
            return Ok(());
        }
        let used = task.attempts + 1;
        let contract = &task.contract;
        if used >= contract.budget.max_attempts {
            self.store.transition(
                task_id,
                S::NeedsHelp,
                &format!("after {used} attempts: {reason}"),
                TaskFields {
                    attempts: Some(used),
                    ..Default::default()
                },
            )?;
        } else {
            let later = if backoff {
                now() + 15.0 * 4f64.powi((used - 1) as i32)
            } else {
                0.0
            };
            let anybody = if WITHOUT_MEMORY.contains(&contract.kind) {
                Some(None)
            } else {
                None
            };
            self.store.transition(
                task_id,
                S::Ready,
                reason,
                TaskFields {
                    attempts: Some(used),
                    not_before: Some(later),
                    agent_id: anybody,
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    }
}

impl crate::adapters::registry::Office for Orchestrator {
    fn settings(&self) -> Rc<Settings> {
        Rc::clone(&self.settings)
    }

    fn db(&self) -> Rc<Database> {
        Rc::clone(&self.db)
    }

    fn supplies(&self) -> Rc<Supplies> {
        Rc::clone(&self.supplies)
    }

    fn providers(&self) -> Rc<Providers> {
        Rc::clone(&self.providers)
    }

    fn inference_gate(&self, provider: &str) -> BrokerGate {
        Orchestrator::inference_gate(self, provider)
    }

    fn record_answer(&self, provider: &str) -> OnAnswer {
        Orchestrator::record_answer(self, provider)
    }
}

impl PullOffice for Orchestrator {
    fn seniors(&self, job: &Job) -> Vec<AgentDef> {
        match self.judges(job) {
            Ok(found) => found,
            Err(error) => {
                log::error!("selecting judges: {error}");
                Vec::new()
            }
        }
    }

    fn result(&self, task_id: &str) -> String {
        match self.result_text(task_id) {
            Ok(text) => text,
            Err(error) => {
                log::error!("reading the result of {task_id}: {error}");
                String::new()
            }
        }
    }
}
