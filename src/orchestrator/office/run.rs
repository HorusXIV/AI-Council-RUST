//! Office lifetime, wakeups and background work.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use futures_util::FutureExt;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixDatagram;
use tokio::sync::Notify;

use super::{AlreadyRunning, OfficeError, Orchestrator};
use crate::models::{Task, now};
use crate::workspace::{Shown, Workspaces};

/// Acquire this before recovery. Never unlink the lock file, since another
/// process could then acquire a lock on a different inode.
pub struct OfficeLock {
    _file: Flock<File>,
    socket_path: PathBuf,
}

impl OfficeLock {
    pub fn acquire(root: &Path) -> Result<Self, OfficeError> {
        let state = root.join("state");
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(state.join("orchestrator.lock"))?;
        let lock = match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => lock,
            Err((_, Errno::EAGAIN)) => return Err(AlreadyRunning.into()),
            Err((_, error)) => return Err(io::Error::from(error).into()),
        };
        Ok(Self {
            _file: lock,
            socket_path: state.join("wake.sock"),
        })
    }

    /// Bind only after recovery. The listener owns the lock until it closes.
    pub fn listen(self) -> Result<Listener, OfficeError> {
        match fs::symlink_metadata(&self.socket_path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                fs::remove_file(&self.socket_path)?;
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a socket", self.socket_path.display()),
                ).into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let socket = UnixDatagram::bind(&self.socket_path)?;
        let metadata = fs::symlink_metadata(&self.socket_path)?;
        Ok(Listener {
            socket,
            identity: (metadata.dev(), metadata.ino()),
            lock: self,
        })
    }
}

pub struct Listener {
    socket: UnixDatagram,
    identity: (u64, u64),
    lock: OfficeLock,
}

impl Listener {
    /// An in-process notification, a datagram or the next scheduled event
    /// can each bring the next round forward.
    pub async fn sleep(
        &self,
        wake: &Notify,
        tick: f64,
        next_event_at: Option<f64>,
    ) -> Result<(), OfficeError> {
        let seconds = next_event_at
            .map(|at| tick.min((at - now()).max(0.01)))
            .unwrap_or(tick);
        let delay = Duration::try_from_secs_f64(seconds)
            .map_err(|error| OfficeError::Invalid(error.to_string()))?;
        let mut packet = [0u8; 16];
        tokio::select! {
            _ = wake.notified() => {}
            result = self.socket.recv(&mut packet) => { result?; }
            _ = tokio::time::sleep(delay) => {}
        }
        Ok(())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let path = &self.lock.socket_path;
        match fs::symlink_metadata(path) {
            Ok(metadata) if (metadata.dev(), metadata.ino()) == self.identity => {
                if let Err(error) = fs::remove_file(path) {
                    if error.kind() != io::ErrorKind::NotFound {
                        log::error!("removing {}: {error}", path.display());
                    }
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => log::error!("checking {}: {error}", path.display()),
        }
    }
}

/// Keep a panic in one local future on the same error path as an ordinary
/// failure, preserving its message for the task record.
pub async fn isolate<T>(
    step: impl Future<Output = Result<T, OfficeError>>,
) -> Result<T, OfficeError> {
    match AssertUnwindSafe(step).catch_unwind().await {
        Ok(result) => result,
        Err(payload) => {
            let message = payload.downcast_ref::<String>().map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("panic without a message");
            Err(OfficeError::Invalid(message.to_owned()))
        }
    }
}

impl Orchestrator {
    pub fn stop(&self) {
        self.stopping.set(true);
        self.wake();
    }

    /// Schedule at most one delivery or pull request step for a job.
    pub fn for_job<F>(self: &Rc<Self>, job_id: &str, step: F)
    where
        F: Future<Output = Result<(), OfficeError>> + 'static,
    {
        if self.following.borrow().contains_key(job_id) {
            return;
        }
        struct Cleanup {
            office: Rc<Orchestrator>,
            id: String,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.office.following.borrow_mut().remove(&self.id);
                self.office.wake();
            }
        }
        let cleanup = Cleanup {
            office: Rc::clone(self),
            id: job_id.to_owned(),
        };
        let handle = tokio::task::spawn_local(async move {
            let cleanup = cleanup;
            if let Err(error) = isolate(step).await {
                log::error!("following up on job {}: {error}", cleanup.id);
            }
        });
        self.following.borrow_mut().insert(job_id.to_owned(), handle);
    }

    pub async fn change(&self, task: &Task) -> Result<Shown, OfficeError> {
        let integration = Workspaces::branch(&task.job_id, None);
        let branch = Workspaces::branch(&task.job_id, Some(&task.id));
        Ok(self.workspaces.shown(&task.job_id, &integration, &branch).await?)
    }
}

use std::collections::HashMap;
use std::os::unix::fs::DirBuilderExt;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::adapters::base::Adapter;
use crate::compat;
use crate::mailbox::agent_socket::Identity;
use crate::mailbox::mailbox::NEEDS_TURN;
use crate::models::{AgentDef, Job, JobState, Message, Outcome, TaskKind, HELP};
use crate::orchestrator::delivery;
use crate::orchestrator::forms;
use crate::orchestrator::prompts::{self, RescueOptions, WorkOptions};
use crate::orchestrator::states;
use crate::orchestrator::tidy;
use crate::security::cache;
use crate::security::policy::judge;
use crate::security::sandbox;

use super::{
    KEEP_ANSWERS, MAX_STARTS, MISTAKE, PAUSED, PRESSURE, RESCUED,
    RESUME_VALIDATION, WITHOUT_MEMORY,
};

struct BesideGuard {
    cancel: CancellationToken,
    handles: Vec<JoinHandle<()>>,
}

impl Drop for BesideGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        for handle in &self.handles {
            handle.abort();
        }
    }
}

struct ShutdownOnDrop {
    office: Rc<Orchestrator>,
    armed: bool,
}

impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        if !self.armed || self.office.skip_shutdown.get() {
            return;
        }
        let tokens: Vec<CancellationToken> = {
            let attempts = self.office.attempt_tokens.borrow();
            let following = self.office.following_tokens.borrow();
            attempts
                .values()
                .chain(following.values())
                .cloned()
                .collect()
        };
        for token in tokens {
            token.cancel();
        }
        let handles: Vec<JoinHandle<()>> = {
            let mut following = self.office.following.borrow_mut();
            following.drain().map(|(_, handle)| handle).collect()
        };
        for handle in handles {
            handle.abort();
        }
        if let Err(error) = self.office.store.recover("", true) {
            log::error!("recovering after the office was cancelled: {error}");
        }
    }
}

impl Orchestrator {
    pub async fn run(self: &Rc<Self>, until_idle: bool) -> Result<(), OfficeError> {
        let mut lock = Some(OfficeLock::acquire(&self.settings.root)?);
        let mut drop_guard = ShutdownOnDrop {
            office: Rc::clone(self),
            armed: true,
        };
        let beside_cancel = CancellationToken::new();
        let mut beside = BesideGuard {
            cancel: beside_cancel.clone(),
            handles: Vec::new(),
        };
        {
            let office = Rc::clone(self);
            let cancel = beside_cancel.clone();
            beside.handles.push(tokio::task::spawn_local(async move {
                office.report(cancel).await;
            }));
            let office = Rc::clone(self);
            let cancel = beside_cancel.clone();
            beside.handles.push(tokio::task::spawn_local(async move {
                office.tidy_up(cancel).await;
            }));
            if self.settings.computer.keep_awake {
                let office = Rc::clone(self);
                let cancel = beside_cancel.clone();
                beside.handles.push(tokio::task::spawn_local(async move {
                    office.stay_awake(cancel).await;
                }));
            }
        }
        let mut listener: Option<Listener> = None;
        let outcome: Result<(), OfficeError> = async {
            self.clean_up_after_a_crash().await?;
            listener = Some(lock.take().expect("lock held").listen()?);
            while !self.stopping.get() {
                self.tick()?;
                if until_idle && self.idle()? {
                    break;
                }
                let next = self.store.next_event_at()?;
                listener
                    .as_ref()
                    .expect("listener open")
                    .sleep(&self.wake_notify, self.settings.timing.tick, next)
                    .await?;
            }
            Ok(())
        }
        .await;
        beside_cancel.cancel();
        for handle in beside.handles.drain(..) {
            let _ = handle.await;
        }
        let shutdown = self.shut_down().await;
        drop_guard.armed = false;
        drop(listener);
        outcome?;
        shutdown
    }

    async fn clean_up_after_a_crash(&self) -> Result<(), OfficeError> {
        if let Err(error) = sandbox::kill_all(&self.settings.slice).await {
            log::debug!("stopping leftover sandboxes: {error}");
        }
        for job in self.store.jobs()? {
            if matches!(job.state, JobState::Active | JobState::Paused) {
                self.workspaces.recover(&job.id).await?;
            }
        }
        for task_id in self.store.recover(&self.owner, false)? {
            log::info!("recovered {task_id}");
        }
        let run_dir = self.settings.run_dir();
        let path = run_dir.clone();
        let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(&path)).await;
        fs::create_dir_all(&run_dir)?;
        self.db.set_flag(PRESSURE, None)?;
        let before = self.office_now() - KEEP_ANSWERS;
        self.db.tx(|| -> Result<(), crate::db::DbError> {
            self.db.execute("DELETE FROM gauges", &[])?;
            self.db
                .execute("DELETE FROM answers WHERE at < ?", &[&before])?;
            Ok(())
        })?;
        Ok(())
    }

    async fn report(self: &Rc<Self>, cancel: CancellationToken) {
        let mut last: HashMap<String, crate::models::Gauge> = HashMap::new();
        loop {
            let gauges: Vec<(String, crate::models::Gauge)> = {
                let adapters = self.adapters.borrow();
                adapters
                    .iter()
                    .filter_map(|(name, adapter)| {
                        adapter.gauge().map(|gauge| (name.clone(), gauge))
                    })
                    .collect()
            };
            for (name, gauge) in gauges {
                if last.get(&name) != Some(&gauge) {
                    if let Err(error) = self.save_gauge(&name, &gauge) {
                        log::error!("saving the gauge of {name}: {error}");
                    }
                    last.insert(name, gauge);
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }

    async fn tidy_up(self: &Rc<Self>, cancel: CancellationToken) {
        loop {
            let before = self.office_now() - self.settings.computer.keep_days * 86400.0;
            let result: Result<(), OfficeError> = async {
                for job_id in tidy::tidy_up(
                    &self.db,
                    &self.settings.worktrees(),
                    &self.settings.homes(),
                    before,
                )? {
                    log::info!("removed the clone of {job_id}");
                }
                let folder = self.settings.downloads().join("files");
                let _ = tokio::task::spawn_blocking(move || cache::sweep(&folder, before))
                    .await;
                Ok(())
            }
            .await;
            if let Err(error) = result {
                log::error!("tidying up: {error}");
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(3600)) => {}
            }
        }
    }

    async fn stay_awake(self: &Rc<Self>, cancel: CancellationToken) {
        let mut computer = {
            let make = self.awake_fn.borrow();
            make()
        };
        let outcome: Result<(), OfficeError> = async {
            loop {
                let killed = self
                    .db
                    .flag(super::KILL)?
                    .is_some_and(|value| !value.is_empty());
                let paused = self
                    .db
                    .flag(PAUSED)?
                    .is_some_and(|value| !value.is_empty());
                let working = !(killed || paused || self.idle()?);
                let wanted = working && {
                    let mains = self.on_mains_fn.borrow();
                    mains()?
                };
                computer.keep(wanted).await?;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                }
            }
            Ok(())
        }
        .await;
        let released = computer.keep(false).await;
        if let Err(error) = outcome {
            log::error!("keeping the computer awake: {error}");
        }
        if let Err(error) = released {
            log::error!("releasing the wake lock: {error}");
        }
    }

    pub async fn shut_down(&self) -> Result<(), OfficeError> {
        self.cancel_all().await;
        self.store.recover("", true)?;
        let adapters: Vec<Rc<dyn Adapter>> = {
            let adapters = self.adapters.borrow();
            adapters.values().cloned().collect()
        };
        for adapter in adapters {
            adapter.aclose().await;
        }
        Ok(())
    }

    pub async fn cancel_all(&self) {
        let tokens: Vec<CancellationToken> = {
            let attempts = self.attempt_tokens.borrow();
            let following = self.following_tokens.borrow();
            attempts
                .values()
                .chain(following.values())
                .cloned()
                .collect()
        };
        for token in tokens {
            token.cancel();
        }
        let handles: Vec<JoinHandle<()>> = {
            let mut attempts = self.attempts.borrow_mut();
            let mut following = self.following.borrow_mut();
            attempts
                .drain()
                .map(|(_, handle)| handle)
                .chain(following.drain().map(|(_, handle)| handle))
                .collect()
        };
        for handle in handles {
            let _ = handle.await;
        }
    }

    pub fn tick(self: &Rc<Self>) -> Result<(), OfficeError> {
        if self
            .db
            .flag(super::KILL)?
            .is_some_and(|value| !value.is_empty())
        {
            let tokens: Vec<CancellationToken> = {
                let attempts = self.attempt_tokens.borrow();
                let following = self.following_tokens.borrow();
                attempts
                    .values()
                    .chain(following.values())
                    .cloned()
                    .collect()
            };
            for token in tokens {
                token.cancel();
            }
            if self.attempts.borrow().is_empty() {
                self.store.recover("", true)?;
            }
            return Ok(());
        }
        self.store.recover(&self.owner, false)?;
        self.store.advance()?;
        self.create_reply_turns()?;
        self.follow_up()?;
        let paused = self
            .db
            .flag(PAUSED)?
            .is_some_and(|value| !value.is_empty());
        if !paused {
            self.dispatch()?;
            self.move_pull_requests()?;
        }
        self.store.finish_jobs()?;
        for job_id in delivery::due(&self.db)? {
            let office = Rc::clone(self);
            let id = job_id.clone();
            self.for_job(&job_id, async move {
                delivery::keep(&office.settings, &office.db, &id)
                    .await
                    .map_err(OfficeError::from)
            });
        }
        Ok(())
    }

    fn move_pull_requests(self: &Rc<Self>) -> Result<(), OfficeError> {
        for mut pull in self.pulls.due()? {
            let job_id = pull.job_id.clone();
            let office = Rc::clone(self);
            self.for_job(&job_id, async move {
                office.pulls.step(&mut pull).await.map_err(OfficeError::from)
            });
        }
        Ok(())
    }

    fn dispatch(self: &Rc<Self>) -> Result<(), OfficeError> {
        let ready = self.store.dispatchable()?;
        if ready.is_empty() {
            return Ok(());
        }
        let reason = {
            let pressure = self.pressure_fn.borrow();
            pressure(&self.settings.concurrency, &self.settings.root)?
        };
        if reason != *self.pressure.borrow() {
            match &reason {
                Some(reason) => log::warn!("starting nothing new: {reason}"),
                None => log::warn!("there is room for work again"),
            }
            *self.pressure.borrow_mut() = reason.clone();
            self.db.set_flag(PRESSURE, reason.as_deref())?;
        }
        if reason.is_some() {
            return Ok(());
        }
        let staff = self.settings.staff();
        let mut busy = self.store.busy_agents()?;
        let mut turns: HashMap<String, i64> = HashMap::new();
        for agent_id in &busy {
            let provider = staff
                .get(agent_id)
                .ok_or_else(|| OfficeError::Invalid(format!("unknown agent {agent_id}")))?
                .provider;
            *turns.entry(provider).or_insert(0) += 1;
        }
        let mut started = 0usize;
        for task in ready {
            if started == MAX_STARTS {
                self.wake();
                break;
            }
            if self.attempts.borrow().contains_key(&task.id) {
                continue;
            }
            let Some(agent) = self.choose(&task, &busy, &turns)? else {
                continue;
            };
            let Some(attempt) = self.store.claim(
                &task.id,
                &agent.id,
                &agent.provider,
                &self.owner,
                self.settings.timing.lease,
            )?
            else {
                continue;
            };
            busy.insert(agent.id.clone());
            *turns.entry(agent.provider.clone()).or_insert(0) += 1;
            started += 1;
            let token = CancellationToken::new();
            self.attempt_tokens
                .borrow_mut()
                .insert(task.id.clone(), token.clone());
            let office = Rc::clone(self);
            let task_id = task.id.clone();
            let handle = tokio::task::spawn_local(async move {
                office.attempt(task, agent, attempt, token).await;
            });
            self.attempts.borrow_mut().insert(task_id, handle);
        }
        Ok(())
    }

    async fn attempt(
        self: &Rc<Self>,
        task: Task,
        agent: AgentDef,
        attempt: String,
        cancel: CancellationToken,
    ) {
        let run_dir = self.settings.run_dir().join(&attempt);
        let beat_cancel = CancellationToken::new();
        let heartbeat = {
            let office = Rc::clone(self);
            let task_id = task.id.clone();
            let attempt_cancel = cancel.clone();
            let beat_cancel = beat_cancel.clone();
            tokio::task::spawn_local(async move {
                if let Err(error) = office.heartbeat(&task_id, attempt_cancel, beat_cancel).await {
                    log::error!("heartbeat of {task_id}: {error}");
                }
            })
        };
        let outcome = isolate(self.perform(&task, &agent, &attempt, run_dir.clone(), cancel.clone())).await;
        match outcome {
            Ok(()) => {
                if cancel.is_cancelled() {
                    if let Err(error) =
                        self.store
                            .end_attempt(&attempt, Outcome::Cancelled, None, "")
                    {
                        log::error!("ending cancelled attempt {attempt}: {error}");
                    }
                }
            }
            Err(OfficeError::Cancelled) => {
                if let Err(error) =
                    self.store
                        .end_attempt(&attempt, Outcome::Cancelled, None, "")
                {
                    log::error!("ending cancelled attempt {attempt}: {error}");
                }
            }
            Err(error) => {
                if cancel.is_cancelled() {
                    if let Err(error) =
                        self.store
                            .end_attempt(&attempt, Outcome::Cancelled, None, "")
                    {
                        log::error!("ending cancelled attempt {attempt}: {error}");
                    }
                } else {
                    log::error!("attempt {attempt} of {}: {error}", task.id);
                    let detail = format!("{MISTAKE}{error}");
                    if let Err(error) =
                        self.store
                            .end_attempt(&attempt, Outcome::Error, None, &detail)
                    {
                        log::error!("ending failed attempt {attempt}: {error}");
                    }
                    if let Err(error) = self.give_up(&task.id, &detail) {
                        log::error!("giving up {}: {error}", task.id);
                    }
                }
            }
        }
        beat_cancel.cancel();
        let _ = heartbeat.await;
        self.close_agent_office(&attempt);
        let path = run_dir;
        let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(&path)).await;
        self.attempts.borrow_mut().remove(&task.id);
        self.attempt_tokens.borrow_mut().remove(&task.id);
        self.wake();
    }

    async fn heartbeat(
        &self,
        task_id: &str,
        attempt_cancel: CancellationToken,
        beat_cancel: CancellationToken,
    ) -> Result<(), OfficeError> {
        loop {
            if !self
                .store
                .heartbeat(task_id, &self.owner, self.settings.timing.lease)?
            {
                break;
            }
            tokio::select! {
                _ = beat_cancel.cancelled() => return Ok(()),
                _ = attempt_cancel.cancelled() => return Ok(()),
                _ = tokio::time::sleep(Duration::from_secs_f64(self.settings.timing.heartbeat)) => {}
            }
        }
        if states::TERMINAL.contains(&self.store.get(task_id)?.state)
            && !attempt_cancel.is_cancelled()
        {
            attempt_cancel.cancel();
        }
        Ok(())
    }

    fn open_agent_office(&self, who: Identity, path: &Path) -> io::Result<()> {
        match self
            .agent_office
            .borrow_mut()
            .open(who, path)
            .now_or_never()
        {
            Some(result) => result,
            None => Err(io::Error::other("opening the agent socket did not finish")),
        }
    }

    fn close_agent_office(&self, attempt: &str) {
        let _ = self
            .agent_office
            .borrow_mut()
            .close(attempt)
            .now_or_never();
    }

    async fn perform(
        self: &Rc<Self>,
        task: &Task,
        agent: &AgentDef,
        attempt: &str,
        run_dir: PathBuf,
        cancel: CancellationToken,
    ) -> Result<(), OfficeError> {
        let job = self.store.job(&task.job_id)?;
        let c = task.contract.clone();
        if c.writes() {
            if let Some(commit) = task.commit.as_deref().filter(|commit| !commit.is_empty()) {
                if self.workspaces.is_merged(&job.id, commit).await? {
                    self.store
                        .end_attempt(attempt, Outcome::Ok, None, "was already merged")?;
                    self.complete(&task.id, "was already merged", None)?;
                    return Ok(());
                }
            }
        }
        if c.writes() && (task.reason == RESUME_VALIDATION || task.reason == RESCUED) {
            self.store.end_attempt(
                attempt,
                Outcome::Ok,
                None,
                "continued with the validation",
            )?;
            let rescue_agent = if task.reason == RESCUED {
                self.store
                    .children(&task.id, TaskKind::Rescue)?
                    .last()
                    .and_then(|rescue| rescue.agent_id.clone())
            } else {
                None
            };
            self.validate_cancel(
                &job,
                task,
                agent,
                attempt,
                rescue_agent.as_deref(),
                cancel,
            )
            .await?;
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OfficeError::Cancelled);
        }
        fs::create_dir_all(&run_dir)?;
        let (workspace, notes) = self.workspace(&job, task, agent, attempt).await?;
        let resumed = self.session(&job, task, agent)?;
        let messages = self.messages_for(task, agent)?;
        if c.kind == TaskKind::Reply && messages.is_empty() {
            self.store
                .end_attempt(attempt, Outcome::Ok, None, "nothing left to answer")?;
            self.complete(&task.id, "nothing left to answer", None)?;
            return Ok(());
        }
        let prompt = self
            .prompt(
                &job,
                task,
                agent,
                &messages,
                &notes,
                resumed.is_some(),
            )
            .await?;
        let adapter = {
            let adapters = self.adapters.borrow();
            Rc::clone(adapters.get(&agent.provider).ok_or_else(|| {
                OfficeError::Invalid(format!("no adapter for provider {}", agent.provider))
            })?)
        };
        let written = adapter.written();
        let prompt = if c.kind != TaskKind::Judge {
            let near = crate::references::place(&self.settings.worktrees(), &job.id);
            let extra = [
                crate::documents::share::note(&self.settings.documents(&job.id), written)?,
                crate::references::note(&near, written)?,
            ];
            let mut parts: Vec<String> = extra
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect();
            parts.push(prompt);
            parts.join("\n\n")
        } else {
            prompt
        };
        let (home_task, session) = match resumed {
            Some((home_task, session)) => (home_task, Some(session)),
            None => (task.id.clone(), None),
        };
        let home = self.settings.homes().join(&home_task).join(&agent.id);
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(&home)?;
        let folder = self.gate.folder(task, attempt);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("prompt.md"), &prompt)?;
        let office_socket = run_dir.join("office.sock");
        self.open_agent_office(
            Identity::new(
                agent.id.clone(),
                task.id.clone(),
                job.id.clone(),
                attempt.to_string(),
                c.kind,
            ),
            &office_socket,
        )?;
        let limit = (agent.turn_timeout as f64)
            .min(c.budget.turn_timeout as f64)
            .min(c.deadline.unwrap_or(9e12) - crate::models::now());
        let objection_office = Rc::clone(self);
        let objection_agent = agent.clone();
        let objection_task = task.clone();
        let objection = Rc::new(move || {
            match objection_office.objection(&objection_agent, &objection_task) {
                Ok(reason) => reason,
                Err(error) => {
                    log::error!("checking an objection: {error}");
                    Some("it could not be checked whether the task may go on".to_string())
                }
            }
        });
        let turn = crate::adapters::base::Turn {
            attempt_id: attempt.to_string(),
            job: job.clone(),
            task: task.clone(),
            agent: agent.clone(),
            prompt,
            workspace,
            writable: c.writes(),
            git_dir: self.workspaces.repo(&job.id),
            home,
            run_dir,
            log: folder.join("turn.log"),
            timeout: limit.max(1.0),
            session_id: session,
            office_socket: Some(office_socket),
            used: self.store.usage(&task.id)?,
            schema: forms::SCHEMAS.get(&c.kind).cloned(),
            objection,
            cancel: cancel.clone(),
        };
        let result = AssertUnwindSafe(adapter.run(turn)).catch_unwind().await;
        self.close_agent_office(attempt);
        if !c.writes() {
            self.workspaces
                .remove(&job.id, &format!("read-{attempt}"))
                .await?;
        }
        let result = match result {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        };
        if cancel.is_cancelled() || result.outcome == Outcome::Cancelled {
            self.store
                .end_attempt(attempt, Outcome::Cancelled, None, "")?;
            return Ok(());
        }
        fs::write(folder.join("result.md"), &result.text)?;
        self.store.end_attempt(
            attempt,
            result.outcome,
            Some(result.usage.clone()),
            &result.detail,
        )?;
        let broken = result.outcome == Outcome::Error;
        self.store.save_session(
            &agent.id,
            &home_task,
            &agent.provider,
            if broken {
                None
            } else {
                result.session_id.as_deref()
            },
        )?;
        if result.outcome == Outcome::Ok || result.usage.total() != 0 {
            let ids: Vec<&str> = messages.iter().map(|message| message.id.as_str()).collect();
            self.mailbox.mark_read(&agent.id, ids)?;
        }
        self.mailbox.reopen_unanswered(&agent.id)?;
        self.route_cancel(
            &job,
            task,
            agent,
            attempt,
            &result,
            &messages,
            cancel,
        )
        .await?;
        Ok(())
    }

    async fn workspace(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        attempt: &str,
    ) -> Result<(PathBuf, String), OfficeError> {
        let c = &task.contract;
        if c.writes() {
            return self
                .update_from_integration(job, task, &agent.id)
                .await;
        }
        let subject = match task.parent_id.as_deref().filter(|id| !id.is_empty()) {
            Some(parent_id) => Some(self.store.get(parent_id)?),
            None => None,
        };
        let mut commit = self.workspaces.head(&job.id, None).await?;
        if let Some(subject) = &subject {
            if c.kind == TaskKind::Review
                && subject
                    .commit
                    .as_deref()
                    .is_some_and(|commit| !commit.is_empty())
            {
                commit = subject.commit.clone().unwrap_or_default();
            } else if (c.kind == TaskKind::Reply || HELP.contains(&c.kind))
                && self.workspaces.tree(&job.id, &subject.id).exists()
            {
                return Ok((self.workspaces.tree(&job.id, &subject.id), String::new()));
            }
        }
        let path = self
            .workspaces
            .checkout(&job.id, &format!("read-{attempt}"), &commit)
            .await?;
        Ok((path, String::new()))
    }

    fn session(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
    ) -> Result<Option<(String, String)>, OfficeError> {
        if WITHOUT_MEMORY.contains(&task.contract.kind) {
            return Ok(None);
        }
        if task.contract.kind == TaskKind::Reply {
            return Ok(self.store.latest_session(&agent.id, &job.id)?);
        }
        Ok(self
            .store
            .session(&agent.id, &task.id)?
            .filter(|session| !session.is_empty())
            .map(|session| (task.id.clone(), session)))
    }

    fn messages_for(&self, task: &Task, agent: &AgentDef) -> Result<Vec<Message>, OfficeError> {
        if task.contract.kind == TaskKind::Review || HELP.contains(&task.contract.kind) {
            return Ok(Vec::new());
        }
        if task.contract.kind == TaskKind::Reply {
            return Ok(self
                .mailbox
                .inbox(&agent.id, None, true, false)?
                .into_iter()
                .filter(|message| {
                    message.job_id == task.job_id && NEEDS_TURN.contains(&message.r#type)
                })
                .collect());
        }
        Ok(self.mailbox.inbox(&agent.id, Some(&task.id), true, false)?)
    }

    async fn prompt(
        &self,
        job: &Job,
        task: &Task,
        agent: &AgentDef,
        messages: &[Message],
        notes: &str,
        resumed: bool,
    ) -> Result<String, OfficeError> {
        let colleagues: Vec<AgentDef> = {
            let adapters = self.adapters.borrow();
            let staff = self.settings.staff();
            staff
                .values()
                .filter(|colleague| adapters.contains_key(&colleague.provider))
                .cloned()
                .collect()
        };
        let written = {
            let adapters = self.adapters.borrow();
            adapters
                .get(&agent.provider)
                .map(|adapter| adapter.written())
                .unwrap_or(false)
        };
        let kind = task.contract.kind;
        if kind == TaskKind::Reply {
            return Ok(prompts::reply(
                agent, &colleagues, messages, resumed, written,
            ));
        }
        if kind == TaskKind::Plan {
            let schema = forms::SCHEMAS
                .get(&TaskKind::Plan)
                .ok_or_else(|| OfficeError::Invalid("missing plan schema".to_string()))?;
            let reason = if task.attempts != 0 {
                task.reason.as_str()
            } else {
                ""
            };
            return Ok(prompts::plan(agent, task, schema, written, reason));
        }
        if kind == TaskKind::Judge {
            return self
                .pulls
                .prompt(job, task, agent, written)
                .await
                .map_err(OfficeError::from);
        }
        if (kind == TaskKind::Review || HELP.contains(&kind))
            && task
                .parent_id
                .as_deref()
                .is_some_and(|id| !id.is_empty())
        {
            let subject = self.store.get(task.parent_id.as_deref().unwrap_or(""))?;
            let change = self.change(&subject).await?;
            let report = self.store.last_validation(&subject.id)?;
            if kind == TaskKind::Review {
                let remarks = self.remarks(task)?;
                return prompts::review(
                    agent,
                    &subject,
                    &change,
                    report.as_ref(),
                    written,
                    &remarks,
                )
                .map_err(OfficeError::from);
            }
            let said = self.result_text(&subject.id)?;
            if kind == TaskKind::Rescue {
                let schema = forms::SCHEMAS
                    .get(&TaskKind::Rescue)
                    .ok_or_else(|| OfficeError::Invalid("missing rescue schema".to_string()))?;
                let fixed = self.fixed(&subject)?;
                let advice: Vec<String> = self
                    .store
                    .children(&subject.id, TaskKind::Advice)?
                    .iter()
                    .map(|task| self.advice(task))
                    .collect::<Result<Vec<_>, _>>()?;
                let reason = if task.attempts != 0 {
                    task.reason.clone()
                } else {
                    String::new()
                };
                return Ok(prompts::rescue(
                    agent,
                    &subject,
                    &change,
                    report.as_ref(),
                    &said,
                    schema,
                    &RescueOptions {
                        fixed,
                        advice,
                        written,
                        reason,
                    },
                ));
            }
            let schema = forms::SCHEMAS
                .get(&TaskKind::Advice)
                .ok_or_else(|| OfficeError::Invalid("missing advice schema".to_string()))?;
            return Ok(prompts::advice(
                agent,
                &subject,
                &change,
                report.as_ref(),
                &said,
                schema,
                written,
            ));
        }
        let reach = self.settings.reach(&agent.id);
        let mut results = Vec::new();
        let mut related = self.store.dependencies(&task.id)?;
        related.extend(self.store.children(&task.id, TaskKind::Research)?);
        for dep in related {
            if judge(reach, dep.contract.data_policy, job).allowed
                && dep.state == crate::models::TaskState::Completed
            {
                let objective = compat::splitlines(&dep.contract.objective)
                    .first()
                    .copied()
                    .unwrap_or("")
                    .to_string();
                results.push((objective, self.result_text(&dep.id)?));
            }
        }
        let reason = [task.reason.as_str(), notes]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        let decisions = self.decisions.list(&job.id, reach, true)?;
        let report = self.store.last_validation(&task.id)?;
        Ok(prompts::work(
            agent,
            task,
            &colleagues,
            &WorkOptions {
                resumed,
                written,
                reason,
                messages: messages.to_vec(),
                decisions,
                results,
                report,
            },
        ))
    }
}
