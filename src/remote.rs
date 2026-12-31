//! Python module: `remote.py`.
//!
//! The person's repository on GitHub, reached with their own git settings and login.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::compat;
use crate::workspace::{GitError, SourceError, WorkspaceError, as_person};


/// Test hooks that wrap the git functions, like monkeypatching `remote` in the Python tests.
#[derive(Default, Clone)]
pub struct RemoteHooks {
    pub tip_before: Option<Rc<dyn Fn()>>,
    pub push_before: Option<Rc<dyn Fn()>>,
    pub push_after: Option<Rc<dyn Fn()>>,
    pub delete_before: Option<Rc<dyn Fn()>>,
    pub delete_after: Option<Rc<dyn Fn()>>,
    pub address_after: Option<Rc<dyn Fn()>>,
}

thread_local! {
    static HOOKS: RefCell<RemoteHooks> = RefCell::new(RemoteHooks::default());
}

pub fn set_hooks(hooks: RemoteHooks) {
    HOOKS.with(|cell| *cell.borrow_mut() = hooks);
}

pub fn clear_hooks() {
    HOOKS.with(|cell| *cell.borrow_mut() = RemoteHooks::default());
}

fn hook<F: FnOnce(&RemoteHooks) -> Option<Rc<dyn Fn()>>>(pick: F) {
    let found = HOOKS.with(|cell| pick(&cell.borrow()).clone());
    if let Some(callback) = found {
        callback();
    }
}

static GITHUB_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A(?:https://(?:[^@/]+@)?github\.com(?::\d+)?/|ssh://git@(?:ssh\.)?github\.com(?::\d+)?/|git@github\.com:/?)([\w.-]+/[\w.-]+?)(?:\.git)?/?\z",
    )
    .expect("github pattern")
});

/// The owner/name of a complete GitHub address, or `None` when it is not one.
#[allow(non_snake_case)]
pub fn GITHUB(address: &str) -> Option<String> {
    GITHUB_PATTERN
        .captures(address)
        .map(|found| found[1].to_string())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    /// owner/name
    pub repository: String,
    /// the branch into which pull requests go
    pub base: String,
}

/// A failure of [`push`] or [`delete`]: git or the address, or the check right before the command.
#[derive(Debug, PartialEq, Eq)]
pub enum RemoteError<E> {
    Workspace(WorkspaceError),
    Check(E),
}

impl<E> From<WorkspaceError> for RemoteError<E> {
    fn from(error: WorkspaceError) -> Self {
        RemoteError::Workspace(error)
    }
}

impl<E> From<GitError> for RemoteError<E> {
    fn from(error: GitError) -> Self {
        RemoteError::Workspace(error.into())
    }
}

impl<E> From<SourceError> for RemoteError<E> {
    fn from(error: SourceError) -> Self {
        RemoteError::Workspace(error.into())
    }
}

impl<E: fmt::Display> fmt::Display for RemoteError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteError::Workspace(error) => error.fmt(formatter),
            RemoteError::Check(error) => error.fmt(formatter),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for RemoteError<E> {}

/// The address for pushing to `origin`, and which repository on GitHub it is. The person's settings may shorten or
/// replace addresses, so it is the final one, which they may not turn into yet another one. It may not contain a login,
/// because every user of this computer can see the arguments with which git is started.
async fn _address(source: &Path) -> Result<(String, String), WorkspaceError> {
    let said = match as_person(
        source,
        &["remote", "get-url", "--push", "--all", "origin"],
        None,
        None,
    )
    .await
    {
        Ok(said) => said,
        Err(WorkspaceError::Git(_)) => {
            return Err(
                SourceError(format!("{} has no remote `origin`", source.display())).into(),
            );
        }
        Err(other) => return Err(other),
    };
    let found = compat::splitlines(&said);
    if found.len() != 1 {
        return Err(SourceError(format!(
            "the remote `origin` of {} has {} addresses for pushing, not one",
            source.display(),
            found.len()
        ))
        .into());
    }
    let address = found[0].to_string();
    let Some(repository) = GITHUB(&address) else {
        return Err(SourceError(format!(
            "the remote `origin` of {} is not on github.com",
            source.display()
        ))
        .into());
    };
    if address.starts_with("https://") && address.contains('@') {
        return Err(SourceError(format!(
            "the address of the remote `origin` of {} contains a login, which others on this computer could see; take it out with `git remote set-url origin https://github.com/{repository}.git`, and let `gh auth setup-git` log git in",
            source.display()
        ))
        .into());
    }
    for setting in as_person(source, &["config", "--list", "-z"], None, None)
        .await?
        .split('\0')
    {
        let (name, start) = match setting.split_once('\n') {
            Some((name, start)) => (name, start),
            None => (setting, ""),
        };
        if (name.ends_with(".insteadof") || name.ends_with(".pushinsteadof"))
            && address.starts_with(start)
        {
            return Err(SourceError(format!(
                "the git settings of {} replace the address {address} by another one",
                source.display()
            ))
            .into());
        }
    }
    hook(|hooks| hooks.address_after.clone());
    Ok((address, repository))
}

/// Where a job that starts now would open its pull request.
pub async fn origin(source: &Path) -> Result<Origin, WorkspaceError> {
    let (_, repository) = _address(source).await?;
    let base = match as_person(
        source,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        None,
        None,
    )
    .await
    {
        Ok(base) => base,
        Err(WorkspaceError::Git(_)) => {
            return Err(SourceError(format!("{} is not on a branch", source.display())).into());
        }
        Err(other) => return Err(other),
    };
    Ok(Origin { repository, base })
}

async fn _checked(source: &Path, repository: &str) -> Result<String, WorkspaceError> {
    let (address, found) = _address(source).await?;
    if found != repository {
        return Err(SourceError(format!(
            "the remote `origin` of {} is now {found}, not {repository}",
            source.display()
        ))
        .into());
    }
    Ok(address)
}

/// The commit at the end of a branch on GitHub, empty if there is no such branch.
pub async fn tip(
    source: &Path,
    repository: &str,
    branch: &str,
) -> Result<String, WorkspaceError> {
    hook(|hooks| hooks.tip_before.clone());
    let ref_ = format!("refs/heads/{branch}");
    let address = _checked(source, repository).await?;
    let lines = as_person(
        source,
        &["ls-remote", "--heads", &address, &ref_],
        None,
        None,
    )
    .await?;
    for line in compat::splitlines(&lines) {
        if let Some((commit, name)) = line.split_once('\t') {
            if name == ref_ {
                return Ok(commit.to_string());
            }
        }
    }
    Ok(String::new())
}

/// Send a commit from a managed clone. The person's repository only lends its settings and login: git finds the
/// objects of the clone beside its own, and because the address is given, no branch in the repository changes.
/// Only this branch is sent, and only if it still ends with the commit `before` on GitHub; "" means it is new. `check`
/// is called right before that and can stop it with an exception.
pub async fn push<E>(
    source: &Path,
    repository: &str,
    objects: &Path,
    commit: &str,
    branch: &str,
    before: &str,
    check: impl FnOnce() -> Result<(), E>,
) -> Result<(), RemoteError<E>> {
    hook(|hooks| hooks.push_before.clone());
    let address = _checked(source, repository).await?;
    let ref_ = format!("refs/heads/{branch}");
    check().map_err(RemoteError::Check)?;
    let lease = format!("--force-with-lease={ref_}:{before}");
    let target = format!("{commit}:{ref_}");
    let env = HashMap::from([(
        "GIT_ALTERNATE_OBJECT_DIRECTORIES".to_string(),
        objects.to_string_lossy().into_owned(),
    )]);
    as_person(
        source,
        &[
            "push",
            "--quiet",
            "--no-verify",
            "--no-follow-tags",
            "--recurse-submodules=no",
            &lease,
            &address,
            &target,
        ],
        Some(600.0),
        Some(&env),
    )
    .await?;
    hook(|hooks| hooks.push_after.clone());
    Ok(())
}

/// Delete a branch on GitHub, but only if it still ends with this commit. `check` as for `push`.
pub async fn delete<E>(
    source: &Path,
    repository: &str,
    branch: &str,
    commit: &str,
    check: impl FnOnce() -> Result<(), E>,
) -> Result<(), RemoteError<E>> {
    hook(|hooks| hooks.delete_before.clone());
    let address = _checked(source, repository).await?;
    let ref_ = format!("refs/heads/{branch}");
    check().map_err(RemoteError::Check)?;
    let lease = format!("--force-with-lease={ref_}:{commit}");
    let target = format!(":{ref_}");
    as_person(
        source,
        &[
            "push",
            "--quiet",
            "--no-verify",
            "--no-follow-tags",
            "--recurse-submodules=no",
            &lease,
            &address,
            &target,
        ],
        None,
        None,
    )
    .await?;
    hook(|hooks| hooks.delete_after.clone());
    Ok(())
}
