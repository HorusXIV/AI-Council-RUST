//! Python module: `control.py`.
//!
//! What a person can decide, for the CLI and the web page alike.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;

use crate::compat;
use crate::config::Settings;
use crate::db::{Database, DbError};
use crate::mailbox::mailbox::{HUMAN, Mailbox, MailboxError, SendOptions};
use crate::models::{Message, MessageType, TaskState};
use crate::orchestrator::delivery::{self, DeliveryError, NotPossible};
use crate::orchestrator::office::{KILL, PAUSED, wake};
use crate::orchestrator::providers::Providers;
use crate::orchestrator::store::{StoreError, TaskFields, TaskStore};
use crate::remote::GITHUB;
use crate::security::sandbox::{self, SandboxUnavailable};
use crate::workspace::{self, GitError, SourceError, WorkspaceError};

static PASSWORD_IN_ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"//[^/@\s]+@").expect("address pattern"));

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error(transparent)]
    NotPossible(#[from] NotPossible),
    #[error(transparent)]
    Delivery(DeliveryError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Sandbox(#[from] SandboxUnavailable),
}

impl From<DeliveryError> for ControlError {
    fn from(error: DeliveryError) -> Self {
        match error {
            DeliveryError::NotPossible(error) => ControlError::NotPossible(error),
            other => ControlError::Delivery(other),
        }
    }
}

/// Where a person opens the pull request, from the address to which the branch was sent.
pub fn page(address: &str, branch: &str) -> String {
    match GITHUB(address) {
        Some(found) => format!(
            "https://github.com/{found}/pull/new/{}",
            compat::percent_encode(branch, "/")
        ),
        None => "the web page of your git server".to_string(),
    }
}

/// Every method changes the database, wakes the orchestrator and returns what to tell the person.
pub struct Control {
    pub settings: Rc<Settings>,
    pub db: Rc<Database>,
    pub store: TaskStore,
}

fn systemctl_installed() -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|folder| {
            std::fs::metadata(folder.join("systemctl"))
                .is_ok_and(|meta| meta.is_file())
        })
    })
}

/// Runs git for a person's own push: their environment and login, no hooks, and no time limit.
async fn push_git(
    source: &Path,
    git_dir: &Path,
    args: &[OsString],
) -> Result<std::process::Output, ControlError> {
    let mut command = tokio::process::Command::new("git");
    let mut git_dir_arg = b"--git-dir=".to_vec();
    git_dir_arg.extend_from_slice(git_dir.as_os_str().as_bytes());
    command.arg(OsString::from_vec(git_dir_arg));
    command.arg("-c").arg("core.hooksPath=/dev/null");
    command.args(args);
    command.env_clear();
    for (key, value) in std::env::vars_os() {
        let elsewhere = key
            .to_str()
            .is_some_and(|name| workspace::ELSEWHERE.contains(&name));
        if !elsewhere {
            command.env(key, value);
        }
    }
    command.current_dir(source);
    command.stdin(Stdio::inherit());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let child = command.spawn().map_err(|error| {
        WorkspaceError::Git(GitError(format!("git could not be started: git: {error}")))
    })?;
    child.wait_with_output().await.map_err(|error| {
        WorkspaceError::Git(GitError(format!("git could not be waited for: {error}"))).into()
    })
}

impl Control {
    pub fn new(settings: Rc<Settings>, db: Rc<Database>) -> Self {
        let store = TaskStore::new(Rc::clone(&db));
        Self { settings, db, store }
    }

    pub fn pause(&self, provider: Option<&str>) -> Result<String, ControlError> {
        if let Some(name) = provider.filter(|name| !name.is_empty()) {
            return self.provider(name, true);
        }
        self.db.set_flag(PAUSED, Some("1"))?;
        wake(&self.settings);
        Ok("No new turns are started; running ones end normally.".to_string())
    }

    pub fn resume(&self, provider: Option<&str>) -> Result<String, ControlError> {
        if let Some(name) = provider.filter(|name| !name.is_empty()) {
            return self.provider(name, false);
        }
        self.db.tx(|| -> Result<(), ControlError> {
            self.db.set_flag(PAUSED, None)?;
            self.db.set_flag(KILL, None)?;
            Ok(())
        })?;
        wake(&self.settings);
        Ok("Work goes on.".to_string())
    }

    fn provider(&self, name: &str, paused: bool) -> Result<String, ControlError> {
        if !self.settings.providers.contains_key(name) {
            let names = self
                .settings
                .providers
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Err(
                NotPossible(format!("unknown provider {name}; there are {names}")).into(),
            );
        }
        Providers::new(Rc::clone(&self.db)).pause(name, paused, None)?;
        wake(&self.settings);
        Ok(format!(
            "{name} is {}.",
            if paused { "paused" } else { "in use again" }
        ))
    }

    /// The kill switch. Also works if the orchestrator hangs.
    pub async fn stop(&self) -> Result<String, ControlError> {
        self.db.set_flag(KILL, Some("1"))?;
        wake(&self.settings);
        if let Err(error) = sandbox::kill_all(&self.settings.slice).await {
            if !systemctl_installed() {
                return Err(error.into());
            }
            // Like the reference, a systemctl that answers with an error does not fail the switch;
            // the kill flag is already stored and the office will not start anything again.
            log::warn!("stopping the sandboxes with the kill switch: {error}");
        }
        Ok("Stopped. Nothing runs until you resume.".to_string())
    }

    pub fn approve(&self, task_id: &str) -> Result<String, ControlError> {
        self.decide(task_id, "approve", "Approved.")
    }

    pub fn reject(&self, task_id: &str) -> Result<String, ControlError> {
        self.decide(task_id, "reject", "Rejected.")
    }

    fn decide(
        &self,
        task_id: &str,
        decision: &str,
        answer: &str,
    ) -> Result<String, ControlError> {
        self.db.tx(|| -> Result<(), ControlError> {
            self.expect(task_id, TaskState::NeedsApproval)?;
            self.db
                .set_flag(&format!("approval:{task_id}"), Some(decision))?;
            Ok(())
        })?;
        wake(&self.settings);
        Ok(answer.to_string())
    }

    pub fn retry(&self, task_id: &str) -> Result<String, ControlError> {
        self.db.tx(|| -> Result<(), ControlError> {
            self.expect(task_id, TaskState::NeedsHelp)?;
            self.store.start_over(
                task_id,
                "tried again by a person",
                TaskFields {
                    interruptions: Some(0),
                    ..Default::default()
                },
            )?;
            Ok(())
        })?;
        wake(&self.settings);
        Ok("It will be tried again.".to_string())
    }

    fn expect(&self, task_id: &str, state: TaskState) -> Result<(), ControlError> {
        let task = self.store.get(task_id)?;
        if task.state != state {
            return Err(
                NotPossible(format!("{task_id} is {}, not {state}", task.state)).into(),
            );
        }
        Ok(())
    }

    /// A whole job or a single task.
    pub fn cancel(&self, id_: &str) -> Result<String, ControlError> {
        if id_.starts_with("j-") {
            self.store.job(id_)?;
            self.store.cancel_job(id_, "cancelled by a person")?;
        } else {
            self.store.transition(
                id_,
                TaskState::Cancelled,
                "cancelled by a person",
                TaskFields::default(),
            )?;
        }
        wake(&self.settings);
        Ok("Cancelled.".to_string())
    }

    /// Put the result of a finished job into the person's repository as a new branch, with the text for a pull
    /// request. Only a person calls this; `push` also sends the branch to the remote `origin`.
    pub async fn deliver(
        &self,
        job_id: &str,
        branch: Option<&str>,
        push: Option<bool>,
    ) -> Result<String, ControlError> {
        let push = push.unwrap_or(false);
        let done = delivery::deliver(&self.settings, &self.db, job_id, branch, Some(push)).await?;
        let mut lines = vec![done.to_string()];
        if push {
            lines.extend(Self::push(&done.source, &done.branch, &done.commit).await?);
        }
        Ok(lines.join("\n"))
    }

    /// With the person's own git settings and login, but without hooks: a hook may have been part of the change.
    /// Only this one branch is sent, and only if origin does not have it yet.
    pub async fn push(
        source: &Path,
        branch: &str,
        commit: &str,
    ) -> Result<Vec<String>, ControlError> {
        let git_dir = workspace::git_dir(source)?;
        let remote = push_git(
            source,
            &git_dir,
            &[
                OsString::from("remote"),
                OsString::from("get-url"),
                OsString::from("--push"),
                OsString::from("origin"),
            ],
        )
        .await?;
        let address = compat::decode_surrogate(&remote.stdout);
        let address = address.trim();
        if !remote.status.success() || address.is_empty() || address == "origin" {
            return Err(Self::no_origin(branch).into());
        }
        let refname = format!("refs/heads/{branch}");
        let lease = format!("--force-with-lease={refname}:");
        let target = format!("{commit}:{refname}");
        let done = push_git(
            source,
            &git_dir,
            &[
                OsString::from("push"),
                OsString::from("--quiet"),
                OsString::from("--no-follow-tags"),
                OsString::from("--recurse-submodules=no"),
                OsString::from(lease),
                OsString::from("origin"),
                OsString::from(target),
            ],
        )
        .await?;
        if !done.status.success() {
            let said = String::from_utf8_lossy(&done.stderr);
            let trimmed = said.trim();
            let count = trimmed.chars().count();
            let tail: String = if count <= 500 {
                trimmed.to_string()
            } else {
                trimmed.chars().skip(count - 500).collect()
            };
            let tail = PASSWORD_IN_ADDRESS.replace_all(&tail, "//");
            return Err(NotPossible(format!(
                "the branch {branch} is there, but could not be pushed: {tail}"
            ))
            .into());
        }
        Ok(vec![format!(
            "Pushed to origin. Open the pull request: {}",
            page(address, branch)
        )])
    }

    fn no_origin(branch: &str) -> NotPossible {
        NotPossible(format!(
            "the branch {branch} is there, but could not be pushed: there is no remote `origin`"
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send(
        &self,
        task_id: &str,
        recipient: &str,
        body: &str,
        r#type: Option<MessageType>,
        reply_to: Option<&str>,
    ) -> Result<Message, ControlError> {
        let task_id = self.store.get(task_id)?.id;
        let settings = Rc::clone(&self.settings);
        let mailbox = Mailbox::new(
            Rc::clone(&self.db),
            TaskStore::new(Rc::clone(&self.db)),
            self.settings.staff(),
            move |agent_id: &str| settings.reach(agent_id),
        );
        let message = mailbox.send(SendOptions {
            task_id,
            sender: HUMAN.to_string(),
            recipient: recipient.to_string(),
            r#type: r#type.unwrap_or(MessageType::Finding),
            body: body.to_string(),
            reply_to: reply_to.map(str::to_string),
            ..SendOptions::default()
        })?;
        wake(&self.settings);
        Ok(message)
    }
}
