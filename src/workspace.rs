//! Python module: `workspace.py`.
//!
//! Managed clones and worktrees. The user's own repository is only ever read, once, by `git clone`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::future::Future;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::OwnedMutexGuard;

use crate::compat;
use crate::models::{Author, TaskContract, Violation};
use crate::security::protected::{
    CACHES, Change, GITLINK, MAX_CHANGED_FILES, MAX_FILE_SIZE, NOTHING, SECRET_FILES, SYMLINK,
    check_changes, has_key,
    matches, redact, scan_worktree,
};

// Repository content is untrusted: no hooks, no monitors, no external diff programs, no network protocols.
const SAFE: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.symlinks=true",
    "core.untrackedCache=false",
    "commit.gpgSign=false",
    "tag.gpgSign=false",
    "submodule.recurse=false",
    "protocol.allow=never",
    "protocol.file.allow=always",
    "safe.bareRepository=explicit",
    "gc.auto=0",
    "maintenance.auto=false",
    "merge.renames=true",
    "advice.detachedHead=false",
    "user.useConfigOnly=true",
];

static NO_CACHES: LazyLock<Vec<String>> = LazyLock::new(|| {
    CACHES
        .iter()
        .map(|pattern| format!(":(exclude,glob,icase){pattern}"))
        .collect()
});

/// Variables that make git work on another repository than the one in the current folder.
pub const ELSEWHERE: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
];

// Git must not go on alone when this process is killed: the next one could not tell its locks from forgotten ones.
const TOGETHER: &[&str] = &["setpriv", "--pdeathsig", "KILL"];

// What git says if a name or an email is missing or empty.
static NAMELESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"tell me who you are|auto-detection is disabled|empty ident name|only disallowed characters")
        .expect("nameless pattern")
});

static PASSWORD_IN_ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"//[^/@\s]+@").expect("address pattern"));

/// A git command failed, or could not be started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct GitError(pub String);

/// Files in a worktree that git does not follow stand where others now have theirs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InTheWay(pub String);

pub const HOLDS_KEY: &str = "holds a key";
pub const TOO_LARGE: &str = "too large";
/// Bytes of a file in which a key is looked for; GitHub takes no larger ones.
pub const SEARCHED: i64 = 100_000_000;

/// The repository the user named cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SourceError(pub String);

/// An error of the workspace module, telling a failed command apart from an unusable source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    InTheWay(#[from] InTheWay),
    #[error(transparent)]
    Source(#[from] SourceError),
}

impl WorkspaceError {
    pub fn is_git(&self) -> bool {
        matches!(self, WorkspaceError::Git(_) | WorkspaceError::InTheWay(_))
    }

    pub fn is_source(&self) -> bool {
        matches!(self, WorkspaceError::Source(_))
    }
}

/// A change as others may see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shown {
    pub text: String,
    /// Files that are left out, and why.
    #[serde(default)]
    pub missing: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Merge {
    pub old: String,
    pub new: String,
    pub conflicts: Vec<String>,
    /// The result contains work the commit was not validated with.
    pub untested: bool,
    /// Files that only became too big for git by the merge.
    #[serde(default)]
    pub too_big: Vec<String>,
}

type GitFuture = Pin<Box<dyn Future<Output = Result<Vec<u8>, GitError>>>>;

/// Replaces the module-level git function in tests.
pub type GitHook = Rc<dyn Fn(Vec<OsString>, PathBuf, Vec<i32>, Option<Author>) -> GitFuture>;

fn raw_arg(arg: &str) -> OsString {
    OsString::from(arg)
}

fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(|arg| OsString::from(*arg)).collect()
}

fn path_text(bytes: &[u8]) -> String {
    compat::decode_surrogate(bytes)
}

/// The path as `check_changes` sees it. Python decodes git output with `surrogateescape`;
/// Rust strings cannot hold those lone surrogates, so stand them in with an unprintable
/// noncharacter. Valid UTF-8 is left untouched.
fn check_path_text(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let mut out = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                out.push_str(std::str::from_utf8(&rest[..valid]).expect("valid prefix"));
                out.push('\u{fffe}');
                rest = &rest[valid + 1..];
            }
        }
    }
    out
}

enum ReprChar {
    Valid(char),
    Surrogate(u8),
}

fn repr_chars(bytes: &[u8]) -> Vec<ReprChar> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.extend(text.chars().map(ReprChar::Valid));
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                let prefix = std::str::from_utf8(&rest[..valid]).expect("valid prefix");
                out.extend(prefix.chars().map(ReprChar::Valid));
                out.push(ReprChar::Surrogate(rest[valid]));
                rest = &rest[valid + 1..];
            }
        }
    }
    out
}

/// Python's `repr` of a path decoded with `surrogateescape`.
fn python_path_repr(bytes: &[u8]) -> String {
    let chars = repr_chars(bytes);
    let has_single = chars
        .iter()
        .any(|item| matches!(item, ReprChar::Valid('\'')));
    let has_double = chars
        .iter()
        .any(|item| matches!(item, ReprChar::Valid('"')));
    let quote = if has_single && !has_double { '"' } else { '\'' };
    let mut out = String::new();
    out.push(quote);
    for item in chars {
        match item {
            ReprChar::Surrogate(byte) => {
                out.push_str(&format!("\\u{:04x}", 0xdc00 + byte as u32));
            }
            ReprChar::Valid(ch) => match ch {
                '\\' => out.push_str("\\\\"),
                c if c == quote => {
                    out.push('\\');
                    out.push(c);
                }
                '\t' => out.push_str("\\t"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                c if compat::is_printable(c) => out.push(c),
                c => {
                    let code = c as u32;
                    if code <= 0xff {
                        out.push_str(&format!("\\x{code:02x}"));
                    } else if code <= 0xffff {
                        out.push_str(&format!("\\u{code:04x}"));
                    } else {
                        out.push_str(&format!("\\U{code:08x}"));
                    }
                }
            },
        }
    }
    out.push(quote);
    out
}

fn bytes_of(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

fn path_of(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes))
}

fn prefixed_arg(prefix: &[u8], value: &OsStr) -> OsString {
    let mut bytes = prefix.to_vec();
    bytes.extend_from_slice(value.as_bytes());
    OsString::from_vec(bytes)
}

fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        text.to_string()
    } else {
        text.chars().skip(count - limit).collect()
    }
}

fn password_removed(err: &[u8]) -> String {
    let text = String::from_utf8_lossy(err);
    let trimmed = text.trim();
    let tail = tail_chars(trimmed, 800);
    PASSWORD_IN_ADDRESS.replace_all(&tail, "//").into_owned()
}

fn lexical_normalize(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    let mut rooted = false;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => {
                out.push("/");
                rooted = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !rooted {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        if rooted {
            PathBuf::from("/")
        } else {
            PathBuf::from(".")
        }
    } else {
        out
    }
}

/// `Path.resolve()` with `strict=False`: resolve symlinks where possible, keep missing tails.
fn resolve_path(path: &Path) -> PathBuf {
    if let Ok(found) = fs::canonicalize(path) {
        return found;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_default()
            .join(path)
    };
    let mut existing = absolute.as_path();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(base) = fs::canonicalize(existing) {
            let mut result = base;
            for part in tail.iter().rev() {
                result.push(part);
            }
            return lexical_normalize(result);
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                existing = parent;
            }
            _ => return lexical_normalize(absolute),
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

fn append_bytes(base: PathBuf, rest: &[u8]) -> PathBuf {
    let mut bytes = bytes_of(&base);
    bytes.extend_from_slice(rest);
    path_of(bytes)
}

fn expanduser(path: &Path) -> PathBuf {
    let bytes = path.as_os_str().as_bytes();
    if bytes == b"~" || bytes.starts_with(b"~/") {
        if let Some(home) = home_dir() {
            if bytes == b"~" {
                return home;
            }
            return append_bytes(home, &bytes[1..]);
        }
    } else if bytes.starts_with(b"~") {
        if let Some(slash) = bytes.iter().position(|byte| *byte == b'/') {
            if let Ok(user) = std::str::from_utf8(&bytes[1..slash]) {
                if let Ok(Some(found)) = nix::unistd::User::from_name(user) {
                    return append_bytes(found.dir, &bytes[slash..]);
                }
            }
        } else if let Ok(user) = std::str::from_utf8(&bytes[1..]) {
            if let Ok(Some(found)) = nix::unistd::User::from_name(user) {
                return found.dir;
            }
        }
    }
    path.to_path_buf()
}

fn remove_tree_ignore_errors(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

fn remove_locks_deep(path: &Path) {
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let entry_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if meta.is_dir() {
            remove_locks_deep(&entry_path);
        } else if entry.file_name().as_bytes().ends_with(b".lock") {
            let _ = fs::remove_file(&entry_path);
        }
    }
}

fn remove_leftovers(repo: &Path) {
    let worktrees = repo.join("worktrees");
    if let Ok(entries) = fs::read_dir(&worktrees) {
        for entry in entries.flatten() {
            let admin = entry.path();
            if admin.join("locked").exists() {
                if let Some(parent) = repo.parent() {
                    remove_tree_ignore_errors(&parent.join(entry.file_name()));
                }
                remove_tree_ignore_errors(&admin);
            }
        }
    }
    if let Ok(entries) = fs::read_dir(repo) {
        for entry in entries.flatten() {
            if entry.file_name().as_bytes().ends_with(b".lock") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    remove_locks_deep(&repo.join("refs"));
    remove_locks_deep(&worktrees);
}

fn start_new_session(command: &mut Command) -> &mut Command {
    unsafe {
        command.pre_exec(|| {
            let result = nix::unistd::setsid();
            result.map(|_| ()).map_err(|error| {
                std::io::Error::from_raw_os_error(error as i32)
            })
        });
    }
    command
}

async fn spawn_git(
    args: Vec<OsString>,
    cwd: &Path,
    author: Option<&Author>,
) -> Result<Child, GitError> {
    let mut command = Command::new(TOGETHER[0]);
    command.arg(TOGETHER[1]).arg(TOGETHER[2]).arg("git");
    let mut options: Vec<OsString> = Vec::new();
    for item in SAFE {
        options.push(raw_arg("-c"));
        options.push(raw_arg(item));
    }
    if let Some(author) = author {
        options.push(raw_arg("-c"));
        options.push(OsString::from(format!("author.name={}", author.name)));
        options.push(raw_arg("-c"));
        options.push(OsString::from(format!("author.email={}", author.email)));
    }
    options.extend(args);
    command.args(&options);
    let path = std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
    command.env_clear();
    command
        .env("PATH", path)
        .env("HOME", "/nonexistent")
        .env("LC_ALL", "C.UTF-8")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    command.current_dir(cwd);
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.kill_on_drop(false);
    command.spawn().map_err(|error| {
        GitError(format!(
            "git could not be started: {}: {error}",
            TOGETHER[0]
        ))
    })
}

type JobLease = Arc<OwnedMutexGuard<()>>;

tokio::task_local! {
    static JOB_LEASE: JobLease;
}

fn current_lease() -> Option<JobLease> {
    JOB_LEASE.try_with(|lease| lease.clone()).ok()
}

struct KillOnDrop {
    pid: Option<nix::unistd::Pid>,
}

impl KillOnDrop {
    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            let _ = nix::sys::signal::killpg(pid, nix::sys::signal::Signal::SIGKILL);
        }
    }
}

struct WorktreeCleanup {
    lock: Arc<tokio::sync::Mutex<()>>,
    path: PathBuf,
    repo: PathBuf,
    git_hook: Option<GitHook>,
    armed: bool,
}

impl WorktreeCleanup {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WorktreeCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let lock = self.lock.clone();
        let path = self.path.clone();
        let repo = self.repo.clone();
        let git_hook = self.git_hook.clone();
        if let Ok(guard) = lock.clone().try_lock_owned() {
            remove_tree_ignore_errors(&path);
            if let Some(name) = path.file_name() {
                remove_tree_ignore_errors(&repo.join("worktrees").join(name));
            }
            tokio::task::spawn_local(async move {
                let _guard = guard;
                prune_worktree(repo, git_hook).await;
            });
        } else {
            tokio::task::spawn_local(async move {
                let _guard = lock.lock_owned().await;
                let remove_path = path.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    remove_tree_ignore_errors(&remove_path)
                })
                .await;
                if let Some(name) = path.file_name() {
                    remove_tree_ignore_errors(&repo.join("worktrees").join(name));
                }
                prune_worktree(repo, git_hook).await;
            });
        }
    }
}

async fn prune_worktree(repo: PathBuf, git_hook: Option<GitHook>) {
    let args = vec![
        prefixed_arg(b"--git-dir=", repo.as_os_str()),
        raw_arg("worktree"),
        raw_arg("prune"),
    ];
    if let Some(hook) = git_hook {
        let _ = hook(args, repo.clone(), vec![0], None).await;
    } else {
        let _ = git_raw(args, &repo, &[0], None).await;
    }
}

async fn communicate(child: Child) -> Result<std::process::Output, GitError> {
    let lease = current_lease();
    let handle = tokio::task::spawn_local(async move {
        let result = child.wait_with_output().await;
        drop(lease);
        result
    });
    match handle.await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(GitError(format!("git could not be waited for: {error}"))),
        Err(error) => Err(GitError(format!("git task failed: {error}"))),
    }
}

async fn git_raw(
    args: Vec<OsString>,
    cwd: &Path,
    ok: &[i32],
    author: Option<&Author>,
) -> Result<Vec<u8>, GitError> {
    let display: Vec<String> = args
        .iter()
        .take(3)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let child = spawn_git(args, cwd, author).await?;
    let output = communicate(child).await?;
    let code = output.status.code();
    if !code.is_some_and(|code| ok.contains(&code)) {
        let said = String::from_utf8_lossy(&output.stderr);
        let tail = tail_chars(said.trim(), 800);
        return Err(GitError(format!(
            "git {} failed: {tail}",
            display.join(" ")
        )));
    }
    Ok(output.stdout)
}

/// Git in the person's own repository, with their settings and login. Without hooks, because a hook could be part of
/// a change, and without a terminal, so that it cannot stop to ask for a password.
pub async fn as_person(
    source: &Path,
    args: &[&str],
    timeout: Option<f64>,
    env: Option<&HashMap<String, String>>,
) -> Result<String, WorkspaceError> {
    let timeout = timeout.unwrap_or(120.0);
    let what = if args.first() == Some(&"-c") {
        args.get(2).copied().unwrap_or("")
    } else {
        args.first().copied().unwrap_or("")
    };
    let git_dir = git_dir(source)?;
    let child = {
        let mut command_args = os_args(args);
        let mut command = Command::new("git");
        let mut options: Vec<OsString> = vec![
            prefixed_arg(b"--git-dir=", git_dir.as_os_str()),
            raw_arg("-c"),
            raw_arg("core.hooksPath=/dev/null"),
            raw_arg("-c"),
            raw_arg("core.fsmonitor=false"),
        ];
        options.append(&mut command_args);
        command.args(&options);
        command.env_clear();
        for (key, value) in std::env::vars_os() {
            let elsewhere = key
                .to_str()
                .map(|name| ELSEWHERE.contains(&name))
                .unwrap_or(false);
            if !elsewhere {
                command.env(key, value);
            }
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
        command.env("LC_ALL", "C.UTF-8");
        if let Some(extra) = env {
            for (key, value) in extra {
                command.env(key, value);
            }
        }
        start_new_session(&mut command);
        command.current_dir(source);
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        command.kill_on_drop(false);
        command.spawn().map_err(|error| {
            GitError(format!("git could not be started: git: {error}"))
        })
    };
    let mut child = match child {
        Ok(child) => child,
        Err(error) => return Err(error.into()),
    };
    let pid = child.id().map(|pid| nix::unistd::Pid::from_raw(pid as i32));
    let mut killer = KillOnDrop { pid };
    let lease = current_lease();
    let handle = tokio::task::spawn_local(async move {
        let _lease = lease;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let read_stdout = async {
            let mut out = Vec::new();
            if let Some(mut stdout) = stdout {
                stdout.read_to_end(&mut out).await?;
            }
            Ok::<Vec<u8>, std::io::Error>(out)
        };
        let read_stderr = async {
            let mut err = Vec::new();
            if let Some(mut stderr) = stderr {
                stderr.read_to_end(&mut err).await?;
            }
            Ok::<Vec<u8>, std::io::Error>(err)
        };
        let (out, err) = tokio::join!(read_stdout, read_stderr);
        let status = child.wait().await;
        (status, out, err)
    });
    let mut handle = handle;
    let result = match tokio::time::timeout(Duration::from_secs_f64(timeout), &mut handle).await {
        Err(_) => {
            if let Some(pid) = killer.pid.take() {
                let _ = nix::sys::signal::killpg(
                    pid,
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            let _ = handle.await;
            return Err(GitError(format!(
                "git {what} did not finish within {timeout:.0} seconds"
            ))
            .into());
        }
        Ok(joined) => {
            killer.disarm();
            joined
        }
    };
    let (status, out, err) = match result {
        Ok((status, Ok(out), Ok(err))) => (status, out, err),
        Ok((_status, out, err)) => {
            if let Err(error) = out {
                return Err(GitError(format!("git {what} could not be read: {error}")).into());
            }
            let error = err.expect_err("stderr read error");
            return Err(GitError(format!("git {what} could not be read: {error}")).into());
        }
        Err(error) => {
            return Err(GitError(format!("git could not be waited for: {error}")).into());
        }
    };
    let status = status.map_err(|error| {
        GitError(format!("git {what} could not be waited for: {error}"))
    })?;
    if !status.success() {
        let said = password_removed(&err);
        return Err(GitError(format!("git {what} failed: {said}")).into());
    }
    Ok(compat::decode_surrogate(&out).trim().to_string())
}

/// Who the person is as a committer. Unless an agent may be named, it is also the author. The author in their
/// settings does not count: that can be somebody else whose work they commit.
pub async fn person(source: &Path) -> Result<Author, WorkspaceError> {
    let said = match as_person(
        source,
        &["-c", "user.useConfigOnly=true", "var", "GIT_COMMITTER_IDENT"],
        None,
        None,
    )
    .await
    {
        Ok(said) => said,
        Err(WorkspaceError::Git(error)) => {
            if !NAMELESS.is_match(&error.0) {
                return Err(GitError(error.0).into());
            }
            String::new()
        }
        Err(other) => return Err(other),
    };
    static IDENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+) <(.+)> ").expect("ident pattern"));
    let Some(found) = IDENT.captures(&said) else {
        return Err(SourceError(format!(
            "git does not know your name and email in {}; set user.name and user.email",
            source.display()
        ))
        .into());
    };
    Ok(Author {
        name: found.get(1).expect("name").as_str().to_string(),
        email: found.get(2).expect("email").as_str().to_string(),
    })
}

/// Runs git and returns its output unchanged as bytes. A started command always runs to its end.
pub async fn git_raw_command(
    args: &[&str],
    cwd: &Path,
    ok: Option<&[i32]>,
    author: Option<&Author>,
) -> Result<Vec<u8>, GitError> {
    let ok = ok.unwrap_or(&[0]);
    git_raw(os_args(args), cwd, ok, author).await
}

/// Runs git with the clean environment and the guard that ends it with the office.
pub async fn git(
    args: &[&str],
    cwd: &Path,
    ok: Option<&[i32]>,
    author: Option<&Author>,
) -> Result<String, GitError> {
    let out = git_raw_command(args, cwd, ok, author).await?;
    Ok(compat::decode_surrogate(&out))
}

/// Where git keeps the data of this very repository. Left alone, git would also take a repository around it.
pub fn git_dir(source: &Path) -> Result<PathBuf, SourceError> {
    for place in [source.join(".git"), source.to_path_buf()] {
        if place.is_file() || place.join("HEAD").is_file() {
            return Ok(place);
        }
    }
    Err(SourceError(format!(
        "{} is not a git repository any more",
        source.display()
    )))
}

struct RawChange {
    path: Vec<u8>,
    status: String,
    old_mode: String,
    new_mode: String,
    link_target: Option<String>,
    size: i64,
    old_blob: String,
    new_blob: String,
}

impl RawChange {
    fn as_change(&self) -> Change {
        self.as_change_with_path(path_text(&self.path))
    }

    fn as_change_with_path(&self, path: String) -> Change {
        Change {
            path,
            status: self.status.clone(),
            old_mode: self.old_mode.clone(),
            new_mode: self.new_mode.clone(),
            link_target: self.link_target.clone(),
            size: self.size,
            old_blob: self.old_blob.clone(),
            new_blob: self.new_blob.clone(),
        }
    }
}

enum Place<'a> {
    Cwd(&'a Workspaces, PathBuf),
    Bare(&'a Workspaces, String),
}

impl<'a> Place<'a> {
    async fn raw(&self, args: &[OsString]) -> Result<Vec<u8>, GitError> {
        match self {
            Place::Cwd(ws, path) => ws.run_git_raw(args.to_vec(), path, &[0], None).await,
            Place::Bare(ws, job_id) => ws.bare_raw(job_id, args, &[0], None).await,
        }
    }

    async fn raw_str(&self, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.raw(&os_args(args)).await
    }

    async fn text(&self, args: &[&str]) -> Result<String, GitError> {
        Ok(compat::decode_surrogate(&self.raw_str(args).await?))
    }
}

pub struct Workspaces {
    pub root: PathBuf,
    locks: RefCell<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Replaces the module-level `git` function in tests.
    pub git_hook: Option<GitHook>,
    /// `MAX_FILE_SIZE` in the reference, which tests may lower.
    pub max_file_size: i64,
    /// `SEARCHED` in the reference, which tests may lower.
    pub searched: i64,
}

impl Workspaces {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: resolve_path(root.as_ref()),
            locks: RefCell::new(HashMap::new()),
            git_hook: None,
            max_file_size: MAX_FILE_SIZE,
            searched: SEARCHED,
        }
    }

    fn lock_for(&self, job_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .borrow_mut()
            .entry(job_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    async fn with_job<F: Future>(&self, job_id: &str, future: F) -> F::Output {
        let lock = self.lock_for(job_id);
        let guard = lock.lock_owned().await;
        JOB_LEASE.scope(Arc::new(guard), future).await
    }

    async fn run_git_raw(
        &self,
        args: Vec<OsString>,
        cwd: &Path,
        ok: &[i32],
        author: Option<&Author>,
    ) -> Result<Vec<u8>, GitError> {
        if let Some(hook) = &self.git_hook {
            let hook = hook.clone();
            return hook(
                args,
                cwd.to_path_buf(),
                ok.to_vec(),
                author.cloned(),
            )
            .await;
        }
        git_raw(args, cwd, ok, author).await
    }

    async fn run_git_text(
        &self,
        args: Vec<OsString>,
        cwd: &Path,
        ok: &[i32],
        author: Option<&Author>,
    ) -> Result<String, GitError> {
        Ok(compat::decode_surrogate(
            &self.run_git_raw(args, cwd, ok, author).await?,
        ))
    }

    async fn bare_raw(
        &self,
        job_id: &str,
        args: &[OsString],
        ok: &[i32],
        author: Option<&Author>,
    ) -> Result<Vec<u8>, GitError> {
        let repo = self.repo(job_id);
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push(prefixed_arg(b"--git-dir=", repo.as_os_str()));
        full.extend(args.iter().cloned());
        self.run_git_raw(full, &repo, ok, author).await
    }

    pub fn repo(&self, job_id: &str) -> PathBuf {
        self.root.join(job_id).join("repo.git")
    }

    pub fn tree(&self, job_id: &str, name: &str) -> PathBuf {
        self.root.join(job_id).join(name)
    }

    pub fn branch(job_id: &str, name: Option<&str>) -> String {
        format!("council/{job_id}/{}", name.unwrap_or("integration"))
    }

    /// Clone the source and set up the integration branch. Safe to repeat after a crash.
    pub async fn create(&self, job_id: &str, source: &Path) -> Result<String, WorkspaceError> {
        let source = resolve_path(&expanduser(source));
        if !source.join(".git").exists() && !source.join("HEAD").exists() {
            return Err(SourceError(format!(
                "{} is not the root of a git repository",
                source.display()
            ))
            .into());
        }
        if self.root.starts_with(&source) {
            return Err(SourceError(format!(
                "{} contains AI-Council's own workspaces",
                source.display()
            ))
            .into());
        }
        self.with_job(job_id, async move {
            let repo = self.repo(job_id);
            let integration = self.tree(job_id, "integration");
            if !integration.exists() {
                let who = person(&source).await?;
                remove_tree_ignore_errors(&repo.parent().expect("repo parent"));
                fs::create_dir_all(repo.parent().expect("repo parent"))
                    .map_err(|error| GitError(format!("could not create the workspace: {error}")))?;
                let mut clone_args = os_args(&[
                    "clone",
                    "--quiet",
                    "--bare",
                    "--no-hardlinks",
                    "--",
                ]);
                clone_args.push(source.as_os_str().to_os_string());
                clone_args.push(repo.as_os_str().to_os_string());
                self.run_git_raw(clone_args, &self.root, &[0], None).await?;
                self.bare_raw(job_id, &os_args(&["remote", "remove", "origin"]), &[0], None)
                    .await?;
                self.bare_raw(
                    job_id,
                    &os_args(&["config", "user.name", &who.name]),
                    &[0],
                    None,
                )
                .await?;
                self.bare_raw(
                    job_id,
                    &os_args(&["config", "user.email", &who.email]),
                    &[0],
                    None,
                )
                .await?;
                let has_commit = self
                    .bare_raw(
                        job_id,
                        &os_args(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
                        &[0],
                        None,
                    )
                    .await;
                if has_commit.is_err() {
                    return Err(SourceError(format!("{} has no commit yet", source.display())).into());
                }
                let branch = Self::branch(job_id, None);
                let mut add = os_args(&["worktree", "add", "--quiet", "-b", &branch]);
                add.push(integration.as_os_str().to_os_string());
                add.push(raw_arg("HEAD"));
                self.bare_raw(job_id, &add, &[0], None).await?;
            }
            self.head(job_id, None).await.map_err(WorkspaceError::from)
        })
        .await
    }

    /// Remove what git left behind when it was killed. Only while nothing else works on this job.
    pub async fn recover(&self, job_id: &str) -> Result<(), GitError> {
        let repo = self.repo(job_id);
        tokio::task::spawn_blocking(move || remove_leftovers(&repo))
            .await
            .map_err(|error| GitError(format!("could not remove leftovers: {error}")))?;
        let folder = self.marker(job_id, "x").parent().expect("marker parent").to_path_buf();
        let mut names: Vec<String> = Vec::new();
        if let Ok(entries) = fs::read_dir(&folder) {
            for entry in entries.flatten() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        for name in names {
            self.undo_refresh(job_id, &name).await?;
        }
        Ok(())
    }

    /// `_bare` in the reference.
    pub async fn bare(
        &self,
        job_id: &str,
        args: &[&str],
        ok: Option<&[i32]>,
    ) -> Result<String, GitError> {
        let ok = ok.unwrap_or(&[0]);
        let out = self.bare_raw(job_id, &os_args(args), ok, None).await?;
        Ok(compat::decode_surrogate(&out))
    }

    pub async fn head(&self, job_id: &str, name: Option<&str>) -> Result<String, GitError> {
        let branch = Self::branch(job_id, name);
        let out = self
            .bare(
                job_id,
                &["rev-parse", &format!("refs/heads/{branch}")],
                None,
            )
            .await?;
        Ok(out.trim().to_string())
    }

    /// The worktree of a task, created from the current integration branch on first use.
    pub async fn open(&self, job_id: &str, name: &str) -> Result<PathBuf, GitError> {
        let path = self.tree(job_id, name);
        self.with_job(job_id, async move {
            if !path.exists() {
                self.bare_raw(
                    job_id,
                    &os_args(&["worktree", "prune"]),
                    &[0],
                    None,
                )
                .await?;
                let branch = Self::branch(job_id, Some(name));
                let integration = Self::branch(job_id, None);
                let mut args = os_args(&["worktree", "add", "--quiet", "-B", &branch]);
                args.push(path.as_os_str().to_os_string());
                args.push(raw_arg(&integration));
                self.bare_raw(job_id, &args, &[0], None).await?;
            }
            Ok(path)
        })
        .await
    }

    /// A fresh detached checkout, for validation and for readers.
    pub async fn checkout(
        &self,
        job_id: &str,
        name: &str,
        commit: &str,
    ) -> Result<PathBuf, GitError> {
        let path = self.tree(job_id, name);
        self.remove(job_id, name).await?;
        self.with_job(job_id, async move {
            let mut args = os_args(&["worktree", "add", "--quiet", "--detach"]);
            args.push(path.as_os_str().to_os_string());
            args.push(raw_arg(commit));
            self.bare_raw(job_id, &args, &[0], None).await?;
            Ok(path)
        })
        .await
    }

    pub async fn remove(&self, job_id: &str, name: &str) -> Result<(), GitError> {
        self.with_job(job_id, async move {
            let path = self.tree(job_id, name);
            tokio::task::spawn_blocking(move || remove_tree_ignore_errors(&path))
                .await
                .map_err(|error| GitError(format!("could not remove the worktree: {error}")))?;
            self.bare_raw(
                job_id,
                &os_args(&["worktree", "prune"]),
                &[0],
                None,
            )
            .await?;
            Ok(())
        })
        .await
    }

    pub fn git_file(&self, job_id: &str, name: &str) -> String {
        format!("gitdir: {}/worktrees/{name}\n", self.repo(job_id).display())
    }

    /// Commit a worker's changes if they are allowed: (commit, changes, violations, needs review).
    ///
    /// `message` makes the commit message from the changed paths; the author is the person if no other is given.
    /// The commit is None when nothing changed or something is not allowed. All sandboxed processes of the
    /// task must have ended before this runs.
    pub async fn capture<F>(
        &self,
        job_id: &str,
        name: &str,
        contract: &TaskContract,
        message: F,
        author: Option<&Author>,
    ) -> Result<(Option<String>, Vec<Change>, Vec<Violation>, bool), GitError>
    where
        F: FnOnce(&[String]) -> String,
    {
        let path = self.tree(job_id, name);
        let git_file = self.git_file(job_id, name);
        let planted = {
            let scan_path = path.clone();
            tokio::task::spawn_blocking(move || scan_worktree(&scan_path, &git_file))
                .await
                .map_err(|error| GitError(format!("could not scan the worktree: {error}")))?
        };
        if !planted.is_empty() {
            return Ok((None, Vec::new(), planted, false));
        }
        self.with_job(job_id, async move {
            let integration = Self::branch(job_id, None);
            let task_branch = Self::branch(job_id, Some(name));
            let start = self
                .run_git_text(
                    os_args(&["merge-base", &integration, &task_branch]),
                    &path,
                    &[0],
                    None,
                )
                .await?
                .trim()
                .to_string();
            self.stage(&path).await?;
            let tree = self
                .run_git_text(os_args(&["write-tree"]), &path, &[0], None)
                .await?
                .trim()
                .to_string();
            let place = Place::Cwd(self, path.clone());
            let raw_changes = self.changes(&place, &start, &tree).await?;
            let changes: Vec<Change> = raw_changes.iter().map(RawChange::as_change).collect();
            let mut violations: Vec<Violation> = Vec::new();
            if changes.len() > MAX_CHANGED_FILES {
                violations.push(Violation {
                    path: String::new(),
                    rule: format!(
                        "{} changed files, more than {}",
                        changes.len(),
                        MAX_CHANGED_FILES
                    ),
                });
            }
            let mut needs_review = false;
            for raw in &raw_changes {
                let (mut found, review) = if std::str::from_utf8(&raw.path).is_ok() {
                    let change = raw.as_change();
                    check_changes(std::slice::from_ref(&change), contract)
                } else {
                    let checkable = check_path_text(&raw.path);
                    let check_repr = compat::repr_str(&checkable);
                    let raw_repr = python_path_repr(&raw.path);
                    let lossy = path_text(&raw.path);
                    let checked = raw.as_change_with_path(checkable.clone());
                    let (mut found, review) = check_changes(std::slice::from_ref(&checked), contract);
                    for violation in &mut found {
                        if violation.path == check_repr {
                            violation.path = raw_repr.clone();
                        } else if violation.path == checkable {
                            violation.path = lossy.clone();
                        }
                    }
                    (found, review)
                };
                violations.append(&mut found);
                needs_review |= review;
            }
            if violations.is_empty() {
                violations = self.keys_in_changes(&path, &raw_changes).await?;
            }
            if !violations.is_empty() || changes.is_empty() {
                return Ok((None, changes, violations, needs_review));
            }
            let head_tree = self
                .run_git_text(
                    os_args(&["rev-parse", "HEAD^{tree}"]),
                    &path,
                    &[0],
                    None,
                )
                .await?
                .trim()
                .to_string();
            if tree != head_tree {
                let paths: Vec<String> = changes.iter().map(|change| change.path.clone()).collect();
                let text = message(&paths);
                self.run_git_raw(
                    os_args(&["commit", "--quiet", "--no-verify", "--message", &text]),
                    &path,
                    &[0],
                    author,
                )
                .await?;
            }
            let commit = self
                .run_git_text(os_args(&["rev-parse", "HEAD"]), &path, &[0], None)
                .await?
                .trim()
                .to_string();
            Ok((Some(commit), changes, Vec::new(), needs_review))
        })
        .await
    }

    /// Everything but caches. Those stay as they were, whatever the `.gitignore` of the project says about them.
    pub async fn stage(&self, path: &Path) -> Result<(), GitError> {
        let mut args = os_args(&["add", "--all", "--", "."]);
        args.extend(NO_CACHES.iter().map(|pattern| OsString::from(pattern)));
        self.run_git_raw(args, path, &[0], None).await?;
        Ok(())
    }

    async fn keys_in_changes(
        &self,
        path: &Path,
        changes: &[RawChange],
    ) -> Result<Vec<Violation>, GitError> {
        let mut found = Vec::new();
        for change in changes {
            if change.status == "D" {
                continue;
            }
            let name = path_text(&change.path);
            if has_key(&name) {
                found.push(Violation {
                    path: redact(&name),
                    rule: "the name looks like a private key or access token".to_string(),
                });
                continue;
            }
            let blob = self
                .run_git_raw(
                    os_args(&["cat-file", "blob", &change.new_blob]),
                    path,
                    &[0],
                    None,
                )
                .await?;
            let mut lines = key_lines_bytes(&blob);
            if !lines.is_empty()
                && change.old_mode != NOTHING
                && change.old_mode != GITLINK
            {
                let old = self
                    .count(path, &change.old_blob, lines.keys().cloned().collect())
                    .await?;
                for (line, count) in old {
                    if let Some(have) = lines.get_mut(&line) {
                        *have = have.saturating_sub(count);
                    }
                }
                lines.retain(|_, count| *count > 0);
            }
            if !lines.is_empty() {
                found.push(Violation {
                    path: name,
                    rule: "contains something that looks like a private key or access token"
                        .to_string(),
                });
            }
        }
        Ok(found)
    }

    /// How often a blob contains each of the lines. It is read in pieces, because it can be of any size.
    async fn count(
        &self,
        path: &Path,
        blob: &str,
        lines: Vec<Vec<u8>>,
    ) -> Result<HashMap<Vec<u8>, i64>, GitError> {
        let wanted: HashSet<Vec<u8>> = lines.into_iter().collect();
        let longest = wanted.iter().map(Vec::len).max().unwrap_or(0);
        let args = os_args(&["cat-file", "blob", blob]);
        let mut child = spawn_git(args, path, None).await?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let lease = current_lease();
        let handle = tokio::task::spawn_local(async move {
            let wanted_ref = &wanted;
            let stdout_fut = async move {
                let mut found: HashMap<Vec<u8>, i64> = HashMap::new();
                let mut line: Vec<u8> = Vec::new();
                let mut read_error: Option<std::io::Error> = None;
                if let Some(mut stdout) = stdout {
                    let mut buffer = vec![0u8; 1 << 16];
                    loop {
                        match stdout.read(&mut buffer).await {
                            Ok(0) => break,
                            Ok(size) => {
                                let piece = &buffer[..size];
                                let mut parts = piece.split(|byte| *byte == b'\n');
                                let first = parts.next().unwrap_or(&[]);
                                if line.len() < longest + 1 {
                                    let take = (longest + 1 - line.len()).min(first.len());
                                    line.extend_from_slice(&first[..take]);
                                }
                                let others: Vec<&[u8]> = parts.collect();
                                if !others.is_empty() {
                                    let last = others[others.len() - 1];
                                    if wanted_ref.contains(line.as_slice()) {
                                        *found.entry(line.clone()).or_insert(0) += 1;
                                    }
                                    for one in &others[..others.len() - 1] {
                                        if wanted_ref.contains(*one) {
                                            *found.entry(one.to_vec()).or_insert(0) += 1;
                                        }
                                    }
                                    line = last[..last.len().min(longest + 1)].to_vec();
                                }
                            }
                            Err(error) => {
                                read_error = Some(error);
                                break;
                            }
                        }
                    }
                }
                if line_in(wanted_ref, &line) {
                    *found.entry(line.clone()).or_insert(0) += 1;
                }
                (found, read_error)
            };
            let stderr_fut = async move {
                let mut err = Vec::new();
                if let Some(mut stderr) = stderr {
                    let _ = stderr.read_to_end(&mut err).await;
                }
                err
            };
            let ((found, read_error), err) = tokio::join!(stdout_fut, stderr_fut);
            let status = child.wait().await;
            drop(lease);
            (found, err, status, read_error)
        });
        let (found, err, status, read_error) = handle
            .await
            .map_err(|error| GitError(format!("could not count lines: {error}")))?;
        if let Some(error) = read_error {
            return Err(GitError(format!("git cat-file failed: {error}")));
        }
        let status = status.map_err(|error| {
            GitError(format!("git cat-file failed: {error}"))
        })?;
        if !status.success() {
            let said = String::from_utf8_lossy(&err);
            let tail = tail_chars(said.trim(), 800);
            return Err(GitError(format!("git cat-file failed: {tail}")));
        }
        Ok(found)
    }

    /// Changed files that are too big in the new commit or tree. All sizes come from one call.
    pub async fn too_big(&self, path: &Path, old: &str, new: &str) -> Result<Vec<String>, GitError> {
        let listing = self
            .run_git_raw(
                os_args(&["ls-tree", "-rlz", new]),
                path,
                &[0],
                None,
            )
            .await?;
        let mut big: HashSet<Vec<u8>> = HashSet::new();
        for entry in listing.split(|byte| *byte == 0) {
            if entry.is_empty() {
                continue;
            }
            let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let meta = &entry[..tab];
            let name = &entry[tab + 1..];
            let size = meta
                .split(|byte| byte.is_ascii_whitespace())
                .filter(|part| !part.is_empty())
                .last()
                .and_then(|part| std::str::from_utf8(part).ok())
                .and_then(|part| {
                    if part.bytes().all(|byte| byte.is_ascii_digit()) {
                        part.parse::<i64>().ok()
                    } else {
                        None
                    }
                });
            if size.is_some_and(|size| size > self.max_file_size) {
                big.insert(name.to_vec());
            }
        }
        if big.is_empty() {
            return Ok(Vec::new());
        }
        let changed = self
            .run_git_raw(
                os_args(&[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-only",
                    "--no-renames",
                    old,
                    new,
                ]),
                path,
                &[0],
                None,
            )
            .await?;
        let mut found: Vec<String> = changed
            .split(|byte| *byte == 0)
            .filter(|name| big.contains(*name))
            .map(path_text)
            .collect();
        found.sort();
        found.dedup();
        Ok(found)
    }

    /// `run` is git in the right place.
    async fn changes(
        &self,
        place: &Place<'_>,
        old: &str,
        new: &str,
    ) -> Result<Vec<RawChange>, GitError> {
        let raw = place
            .raw_str(&[
                "diff-tree",
                "-r",
                "-z",
                "--raw",
                "--no-renames",
                "--no-abbrev",
                old,
                new,
            ])
            .await?;
        let fields: Vec<&[u8]> = raw.split(|byte| *byte == 0).collect();
        let mut changes = Vec::new();
        for pair in fields.chunks(2) {
            if pair.len() < 2 {
                break;
            }
            let meta = pair[0];
            let name = pair[1];
            let meta = {
                let mut start = 0;
                while start < meta.len() && meta[start] == b':' {
                    start += 1;
                }
                &meta[start..]
            };
            let parts: Vec<&[u8]> = meta.split(|byte| *byte == b' ').collect();
            if parts.len() < 5 {
                continue;
            }
            let old_mode = path_text(parts[0]);
            let new_mode = path_text(parts[1]);
            let before = path_text(parts[2]);
            let blob = path_text(parts[3]);
            let status = path_text(parts[4]);
            let mut link = None;
            if new_mode == SYMLINK {
                let target = place
                    .raw_str(&["cat-file", "blob", &blob])
                    .await?;
                link = Some(path_text(&target));
            }
            let mut size = 0_i64;
            if status != "D" && new_mode != GITLINK {
                let said = place.text(&["cat-file", "-s", &blob]).await?;
                size = said.trim().parse::<i64>().unwrap_or(0);
            }
            changes.push(RawChange {
                path: name.to_vec(),
                status,
                old_mode,
                new_mode,
                link_target: link,
                size,
                old_blob: before,
                new_blob: blob,
            });
        }
        Ok(changes)
    }

    /// The whole change of a task, to keep it or apply it. What others get to see is `shown`.
    pub async fn patch(&self, job_id: &str, name: &str) -> Result<String, GitError> {
        let spec = format!(
            "{}...{}",
            Self::branch(job_id, None),
            Self::branch(job_id, Some(name))
        );
        let out = self
            .bare_raw(
                job_id,
                &os_args(&[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--binary",
                    &spec,
                ]),
                &[0],
                None,
            )
            .await?;
        Ok(compat::decode_surrogate(&out))
    }

    /// What `new` changed since it left `old`, for a prompt. Whole files decide about what is left out, before and
    /// after the change, because the middle of a private key in a diff does not look like one.
    pub async fn shown(&self, job_id: &str, old: &str, new: &str) -> Result<Shown, GitError> {
        let place = Place::Bare(self, job_id.to_string());
        let start = place
            .text(&["merge-base", old, new])
            .await?
            .trim()
            .to_string();
        let mut missing: BTreeMap<String, String> = BTreeMap::new();
        let mut missing_raw: Vec<(Vec<u8>, String)> = Vec::new();
        for change in self.changes(&place, &start, new).await? {
            let why = self.hidden(&place, &change, self.max_file_size).await?;
            if !why.is_empty() {
                missing.insert(path_text(&change.path), why.clone());
                missing_raw.push((change.path.clone(), why));
            }
        }
        let mut paths: Vec<OsString> = vec![raw_arg(".")];
        for (path, _) in &missing_raw {
            let mut bytes = b":(top,exclude,literal)".to_vec();
            bytes.extend_from_slice(path);
            paths.push(OsString::from_vec(bytes));
        }
        let mut args = os_args(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--text",
            &start,
            new,
            "--",
        ]);
        args.extend(paths);
        let text = self
            .bare_raw(job_id, &args, &[0], None)
            .await?;
        Ok(Shown {
            text: compat::decode_surrogate(&text),
            missing,
        })
    }

    /// Why a change is not shown.
    async fn hidden(
        &self,
        place: &Place<'_>,
        change: &RawChange,
        limit: i64,
    ) -> Result<String, GitError> {
        let name = path_text(&change.path);
        if matches(&name, SECRET_FILES.iter().copied()).is_some() || has_key(&name) {
            return Ok(HOLDS_KEY.to_string());
        }
        let mut why = String::new();
        for (mode, blob) in [
            (&change.old_mode, &change.old_blob),
            (&change.new_mode, &change.new_blob),
        ] {
            if mode == NOTHING || mode == GITLINK {
                continue;
            }
            let size_text = place.text(&["cat-file", "-s", blob]).await?;
            let size = size_text.trim().parse::<i64>().unwrap_or(0);
            if size > limit {
                why = TOO_LARGE.to_string();
                continue;
            }
            let bytes = place.raw_str(&["cat-file", "blob", blob]).await?;
            if has_key(&compat::decode_surrogate(&bytes)) {
                return Ok(HOLDS_KEY.to_string());
            }
            let invalid_utf8 = std::str::from_utf8(&bytes).is_err();
            if bytes.contains(&0) || invalid_utf8 {
                if why.is_empty() {
                    why = "not text".to_string();
                }
            }
        }
        Ok(why)
    }

    /// What a push of `head` would publish next to a key, by name: files in any commit since `base`, also if a later
    /// one removed them again, and commits with a key in their message or in a name. `capture` lets no new key in, but
    /// a key that was there before can stand in the same file. Files too large to look into are named as well.
    pub async fn keys(&self, job_id: &str, base: &str, head: &str) -> Result<Vec<String>, GitError> {
        let place = Place::Bare(self, job_id.to_string());
        let mut found: Vec<String> = Vec::new();
        let mut found_set: HashSet<Vec<u8>> = HashSet::new();
        let mut seen: HashSet<(Vec<u8>, String, String)> = HashSet::new();
        let range = format!("{base}..{head}");
        let listing = place.text(&["rev-list", "--reverse", &range]).await?;
        for commit in listing.split_whitespace() {
            let about = place
                .text(&[
                    "show",
                    "--no-patch",
                    "--format=%an%n%ae%n%cn%n%ce%n%B",
                    commit,
                ])
                .await?;
            if redact(&about) != about {
                let key = format!("commit {}", &commit[..commit.len().min(10)]);
                if found_set.insert(key.as_bytes().to_vec()) {
                    found.push(key);
                }
            }
            let parent = format!("{commit}^1");
            for change in self.changes(&place, &parent, commit).await? {
                let this = (
                    change.path.clone(),
                    change.old_blob.clone(),
                    change.new_blob.clone(),
                );
                if !seen.insert(this) {
                    continue;
                }
                let why = self.hidden(&place, &change, self.searched).await?;
                if why == HOLDS_KEY || why == TOO_LARGE {
                    let mut key = redact(&path_text(&change.path));
                    if why == TOO_LARGE {
                        key.push_str(" (too large to look into)");
                    }
                    let identity = if std::str::from_utf8(&change.path).is_err() {
                        let mut raw = vec![0u8];
                        raw.extend_from_slice(&change.path);
                        raw.extend_from_slice(b"\0");
                        raw.extend_from_slice(why.as_bytes());
                        raw
                    } else {
                        key.as_bytes().to_vec()
                    };
                    if found_set.insert(identity) {
                        found.push(key);
                    }
                }
            }
        }
        Ok(found)
    }

    /// Remove the clone of a job that was never submitted.
    pub fn discard(&self, job_id: &str) {
        if let Some(parent) = self.repo(job_id).parent() {
            remove_tree_ignore_errors(parent);
        }
    }

    /// Identifies the content of a worktree, to notice attempts that changed nothing.
    pub async fn fingerprint(&self, job_id: &str, name: &str) -> Result<String, GitError> {
        let path = self.tree(job_id, name);
        let out = self
            .run_git_text(os_args(&["write-tree"]), &path, &[0], None)
            .await?;
        Ok(out.trim().to_string())
    }

    /// Merge a commit with the integration branch in a scratch checkout. The branch itself does not move.
    pub async fn try_merge(
        &self,
        job_id: &str,
        commit: &str,
        message: &str,
    ) -> Result<Merge, GitError> {
        let old = self.head(job_id, None).await?;
        let name = format!("merge-{}", &commit[..commit.len().min(16)]);
        let path = self.checkout(job_id, &name, &old).await?;
        let mut cleanup = WorktreeCleanup {
            lock: self.lock_for(job_id),
            path: path.clone(),
            repo: self.repo(job_id),
            git_hook: self.git_hook.clone(),
            armed: true,
        };
        let work = self.with_job(job_id, async move {
            let base = self
                .run_git_text(
                    os_args(&["merge-base", &old, commit]),
                    &path,
                    &[0],
                    None,
                )
                .await?
                .trim()
                .to_string();
            self.run_git_raw(
                os_args(&[
                    "merge",
                    "--quiet",
                    "--no-ff",
                    "--no-verify",
                    "-m",
                    message,
                    commit,
                ]),
                &path,
                &[0, 1],
                None,
            )
            .await?;
            let conflicts_raw = self
                .run_git_raw(
                    os_args(&[
                        "diff",
                        "--name-only",
                        "--diff-filter=U",
                        "-z",
                    ]),
                    &path,
                    &[0],
                    None,
                )
                .await?;
            let new = self
                .run_git_text(
                    os_args(&["rev-parse", "HEAD"]),
                    &path,
                    &[0],
                    None,
                )
                .await?
                .trim()
                .to_string();
            let ahead = self
                .run_git_text(
                    os_args(&["rev-list", "--count", &format!("HEAD..{commit}")]),
                    &path,
                    &[0],
                    None,
                )
                .await?;
            if conflicts_raw.iter().all(|byte| *byte == 0) && ahead.trim() != "0" {
                return Err(GitError(format!("{commit} could not be merged")));
            }
            let too_big = if conflicts_raw.iter().any(|byte| *byte != 0) {
                Vec::new()
            } else {
                self.too_big(&path, &old, &new).await?
            };
            let mut names: Vec<String> = conflicts_raw
                .split(|byte| *byte == 0)
                .filter(|part| !part.is_empty())
                .map(path_text)
                .collect();
            names.sort();
            Ok(Merge {
                old: old.clone(),
                new,
                conflicts: names,
                untested: base != old,
                too_big,
            })
        });
        let outcome: Result<Merge, GitError> = work.await;
        let removed = self.remove(job_id, &name).await;
        cleanup.disarm();
        removed?;
        outcome
    }

    /// Move the integration branch to a checked merge; fails if it moved in the meantime.
    pub async fn advance(&self, job_id: &str, merge: &Merge) -> Result<(), GitError> {
        self.with_job(job_id, async move {
            let refname = format!("refs/heads/{}", Self::branch(job_id, None));
            self.bare_raw(
                job_id,
                &os_args(&["update-ref", &refname, &merge.new, &merge.old]),
                &[0],
                None,
            )
            .await?;
            let path = self.tree(job_id, "integration");
            self.run_git_raw(
                os_args(&["reset", "--quiet", "--hard"]),
                &path,
                &[0],
                None,
            )
            .await?;
            Ok(())
        })
        .await
    }

    /// How many commits the result of a job adds to what it started from.
    pub async fn commits(&self, job_id: &str, base: &str) -> Result<i64, GitError> {
        let range = format!("{base}..{}", Self::branch(job_id, None));
        let out = self
            .bare_raw(
                job_id,
                &os_args(&["rev-list", "--count", &range]),
                &[0],
                None,
            )
            .await?;
        Ok(compat::decode_surrogate(&out).trim().parse().unwrap_or(0))
    }

    async fn there(
        &self,
        source: &Path,
        place: &Path,
        args: &[OsString],
        ok: &[i32],
    ) -> Result<Vec<u8>, GitError> {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push(prefixed_arg(b"--git-dir=", place.as_os_str()));
        full.extend(args.iter().cloned());
        self.run_git_raw(full, source, ok, None).await
    }

    /// Add the result to the person's own repository as a new branch and return its commit. Nothing that exists
    /// there is changed. `base` is the commit the job started from. `again`: it is fine if the branch is already
    /// there with exactly this result.
    pub async fn deliver(
        &self,
        job_id: &str,
        source: &Path,
        branch: &str,
        base: &str,
        again: Option<bool>,
    ) -> Result<String, WorkspaceError> {
        let again = again.unwrap_or(false);
        let refname = format!("refs/heads/{branch}");
        let commit = self.head(job_id, None).await?;
        let place = git_dir(source)?;
        self.run_git_raw(
            os_args(&["check-ref-format", "--branch", branch]),
            &self.root,
            &[0],
            None,
        )
        .await?;
        let check = self
            .there(
                source,
                &place,
                &os_args(&["cat-file", "-e", &format!("{base}^{{commit}}")]),
                &[0],
            )
            .await;
        if check.is_err() {
            return Err(SourceError(format!(
                "{} is not the repository this job started from",
                source.display()
            ))
            .into());
        }
        let symbolic = self
            .there(
                source,
                &place,
                &os_args(&["symbolic-ref", "--quiet", &refname]),
                &[0, 1],
            )
            .await?;
        if !compat::decode_surrogate(&symbolic).trim().is_empty() {
            return Err(SourceError(format!(
                "{} already has a branch {branch}; choose another name with --branch",
                source.display()
            ))
            .into());
        }
        let found = self
            .there(
                source,
                &place,
                &os_args(&[
                    "for-each-ref",
                    "--format=%(objectname) %(refname)",
                    &refname,
                    &format!("{refname}/**"),
                ]),
                &[0],
            )
            .await?;
        let found = compat::decode_surrogate(&found).trim().to_string();
        if again && found == format!("{commit} {refname}") {
            return Ok(commit);
        }
        let worktree_list = self
            .there(
                source,
                &place,
                &os_args(&["worktree", "list", "--porcelain"]),
                &[0],
            )
            .await?;
        if !found.is_empty()
            || compat::decode_surrogate(&worktree_list).contains(&format!("branch {refname}\n"))
        {
            return Err(SourceError(format!(
                "{} already has a branch {branch}; choose another name with --branch",
                source.display()
            ))
            .into());
        }
        let result = format!("refs/heads/{}", Self::branch(job_id, None));
        let mut fetch = os_args(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
        ]);
        fetch.push(self.repo(job_id).as_os_str().to_os_string());
        fetch.push(raw_arg(&result));
        self.there(source, &place, &fetch, &[0]).await?;
        self.there(
            source,
            &place,
            &os_args(&["update-ref", "--no-deref", &refname, &commit, ""]),
            &[0],
        )
        .await?;
        Ok(commit)
    }

    pub async fn is_merged(&self, job_id: &str, commit: &str) -> Result<bool, GitError> {
        let range = format!("{}..{commit}", Self::branch(job_id, None));
        let out = self
            .bare(
                job_id,
                &["rev-list", "--count", &range],
                None,
            )
            .await?;
        Ok(out.trim() == "0")
    }

    /// Whether a task's branch already contains the whole integration branch.
    pub async fn is_current(&self, job_id: &str, name: &str) -> Result<bool, GitError> {
        let range = format!(
            "{}..{}",
            Self::branch(job_id, Some(name)),
            Self::branch(job_id, None)
        );
        let out = self
            .bare(
                job_id,
                &["rev-list", "--count", &range],
                None,
            )
            .await?;
        Ok(out.trim() == "0")
    }

    /// Bring the integration branch into a task's committed worktree. Returns files with conflict markers. If a
    /// file would become too big for git by that, nothing changes, because it would stay in the history. Nothing
    /// changes either if files are InTheWay.
    pub async fn refresh(
        &self,
        job_id: &str,
        name: &str,
        author: Option<&Author>,
    ) -> Result<Vec<String>, WorkspaceError> {
        let path = self.tree(job_id, name);
        self.with_job(job_id, async move {
            let integration = Self::branch(job_id, None);
            let theirs = self
                .run_git_text(
                    os_args(&["rev-parse", &integration]),
                    &path,
                    &[0],
                    None,
                )
                .await?
                .trim()
                .to_string();
            let counts = self
                .run_git_text(
                    os_args(&[
                        "rev-list",
                        "--left-right",
                        "--count",
                        &format!("HEAD...{theirs}"),
                    ]),
                    &path,
                    &[0],
                    None,
                )
                .await?;
            let numbers: Vec<&str> = counts.split_whitespace().collect();
            if numbers.len() < 2 {
                return Err(GitError(format!("could not count commits: {counts}")).into());
            }
            let ahead = numbers[0].to_string();
            let behind = numbers[1].to_string();
            if behind == "0" {
                return Ok(Vec::new());
            }
            let mut new = theirs.clone();
            let mut conflicts: Vec<Vec<u8>> = Vec::new();
            if ahead != "0" {
                let merged = self
                    .run_git_raw(
                        os_args(&[
                            "merge-tree",
                            "--write-tree",
                            "--no-messages",
                            "--name-only",
                            "-z",
                            "HEAD",
                            &theirs,
                        ]),
                        &path,
                        &[0, 1],
                        None,
                    )
                    .await?;
                let mut stripped = merged.as_slice();
                while stripped.last() == Some(&0) {
                    stripped = &stripped[..stripped.len() - 1];
                }
                let mut parts = stripped.split(|byte| *byte == 0);
                let tree = path_text(parts.next().unwrap_or(&[]));
                conflicts = parts.map(|part| part.to_vec()).collect();
                if !self.too_big(&path, "HEAD", &tree).await?.is_empty() {
                    return Ok(Vec::new());
                }
                let text = if conflicts.is_empty() {
                    "chore: update from integration".to_string()
                } else {
                    "chore: update from integration, unresolved".to_string()
                };
                new = self
                    .run_git_text(
                        os_args(&[
                            "commit-tree",
                            "-p",
                            "HEAD",
                            "-p",
                            &theirs,
                            "-m",
                            &text,
                            &tree,
                        ]),
                        &path,
                        &[0],
                        author,
                    )
                    .await?
                    .trim()
                    .to_string();
            }
            let marker = self.marker(job_id, name);
            {
                let marker_path = marker.clone();
                let commit = new.clone();
                tokio::task::spawn_blocking(move || Self::mark(&marker_path, &commit))
                    .await
                    .map_err(|error| GitError(format!("could not mark the refresh: {error}")))?
                    .map_err(|error| GitError(format!("could not mark the refresh: {error}")))?;
            }
            let merged = self
                .run_git_raw(
                    os_args(&[
                        "merge",
                        "--quiet",
                        "--ff-only",
                        "--no-overwrite-ignore",
                        "--no-verify",
                        &new,
                    ]),
                    &path,
                    &[0],
                    None,
                )
                .await;
            if let Err(error) = merged {
                self.undo_refresh(job_id, name).await?;
                return Err(InTheWay(error.0).into());
            }
            fs::remove_file(&marker)
                .map_err(|error| GitError(format!("could not remove the refresh marker: {error}")))?;
            let mut names: Vec<String> = conflicts.iter().map(|path| path_text(path)).collect();
            names.sort();
            Ok(names)
        })
        .await
    }

    /// A file that is there while git updates the files of a worktree. It names the commit they are updated to.
    pub fn marker(&self, job_id: &str, name: &str) -> PathBuf {
        self.repo(job_id).join("refreshing").join(name)
    }

    pub fn mark(marker: &Path, commit: &str) -> std::io::Result<()> {
        if let Some(parent) = marker.parent() {
            match fs::create_dir(parent) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let mut file = File::create(marker)?;
        file.write_all(commit.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    }

    /// Put the files of a worktree back if git was killed while it updated them. Everything of the worker was in a
    /// commit before. Files that only the update has brought are removed, even if they were written only in part.
    pub async fn undo_refresh(&self, job_id: &str, name: &str) -> Result<(), GitError> {
        let path = self.tree(job_id, name);
        let marker = self.marker(job_id, name);
        let new = fs::read_to_string(&marker)
            .map_err(|error| GitError(format!("could not read the refresh marker: {error}")))?;
        let git_file = self.git_file(job_id, name);
        let scan_path = path.clone();
        let clean = path.exists()
            && tokio::task::spawn_blocking(move || scan_worktree(&scan_path, &git_file))
                .await
                .map_err(|error| GitError(format!("could not scan the worktree: {error}")))?
                .is_empty();
        if !new.is_empty() && clean {
            let head = self
                .run_git_text(os_args(&["rev-parse", "HEAD"]), &path, &[0], None)
                .await?
                .trim()
                .to_string();
            if head != new {
                let index_lock = self.repo(job_id).join("worktrees").join(name).join("index.lock");
                let _ = fs::remove_file(index_lock);
                let added = self
                    .run_git_raw(
                        os_args(&[
                            "diff",
                            "--name-only",
                            "--no-renames",
                            "--diff-filter=A",
                            "-z",
                            "HEAD",
                            &new,
                        ]),
                        &path,
                        &[0],
                        None,
                    )
                    .await?;
                self.run_git_raw(
                    os_args(&["reset", "--quiet", "--hard", "HEAD"]),
                    &path,
                    &[0],
                    None,
                )
                .await?;
                for file in added.split(|byte| *byte == 0).filter(|part| !part.is_empty()) {
                    let mut spec = new.as_bytes().to_vec();
                    spec.push(b':');
                    spec.extend_from_slice(file);
                    let whole = self
                        .run_git_raw(
                            vec![
                                raw_arg("cat-file"),
                                raw_arg("blob"),
                                OsString::from_vec(spec),
                            ],
                            &path,
                            &[0],
                            None,
                        )
                        .await?;
                    let tree_path = path.clone();
                    let file_bytes = file.to_vec();
                    tokio::task::spawn_blocking(move || {
                        Self::remove_part(&tree_path, &file_bytes, &whole)
                    })
                    .await
                    .map_err(|error| GitError(format!("could not remove a partial file: {error}")))?
                    .map_err(|error| GitError(format!("could not remove a partial file: {error}")))?;
                }
            }
        }
        fs::remove_file(&marker)
            .map_err(|error| GitError(format!("could not remove the refresh marker: {error}")))?;
        Ok(())
    }

    fn remove_part(tree: &Path, name: &[u8], whole: &[u8]) -> std::io::Result<()> {
        let file = path_of({
            let mut bytes = bytes_of(tree);
            bytes.push(b'/');
            bytes.extend_from_slice(name);
            bytes
        });
        let Some(parent) = file.parent() else {
            return Ok(());
        };
        if !resolve_path(parent).starts_with(&resolve_path(tree)) {
            return Ok(());
        }
        let there: Vec<u8> = match fs::symlink_metadata(&file) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&file)?;
                link.as_os_str().as_bytes().to_vec()
            }
            Ok(_) => match fs::metadata(&file) {
                Ok(meta) if meta.is_file() => fs::read(&file)?,
                _ => return Ok(()),
            },
            Err(_) => return Ok(()),
        };
        if whole.starts_with(&there) {
            fs::remove_file(&file)?;
        }
        Ok(())
    }
}

fn key_lines_bytes(bytes: &[u8]) -> HashMap<Vec<u8>, i64> {
    let text = compat::decode_surrogate(bytes);
    let mut found: HashMap<Vec<u8>, i64> = HashMap::new();
    if !has_key(&text) {
        return found;
    }
    for line in bytes.split(|byte| *byte == b'\n') {
        if has_key(&compat::decode_surrogate(line)) {
            *found.entry(line.to_vec()).or_insert(0) += 1;
        }
    }
    found
}

fn line_in(wanted: &HashSet<Vec<u8>>, line: &[u8]) -> bool {
    wanted.contains(line)
}
