//! Python module: `validation/gate.py`.

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fancy_regex::Regex as FancyRegex;
use regex::{Regex, RegexBuilder};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::compat;
use crate::config::OrderedMap;
use crate::conventions;
use crate::models::{
    Author, CommandResult, Job, Task, TaskKind, ValidationCommand, ValidationReport, Violation,
};
use crate::orchestrator::store::{StoreError, TaskStore};
use crate::security::protected::redact;
use crate::security::sandbox::{Completed, Limits, Sandbox};
use crate::security::supplies::{Supplies, SuppliesError};
use crate::workspace::{GitError, Workspaces, git_raw_command};

pub const TAIL: usize = 4000;
static NOISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"0x[0-9a-f]+|\d+(\.\d+)?\s?m?s\b|/tmp/\S+").expect("noise pattern")
});

static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(r"^\+(<{7}|>{7}) ")
        .multi_line(true)
        .build()
        .expect("marker pattern")
});

// Seconds until a check is repeated that failed while a registry of packages did not answer. That says nothing about the
// change, and without internet nobody else could make progress either.
pub const OFFLINE: [u64; 5] = [15, 60, 300, 900, 1800];

// The two small helpers from `references.py`, kept local so the gate needs no other module.
const INSIDE: &str = "/references";

fn place(worktrees: &Path, job_id: &str) -> PathBuf {
    worktrees.join(job_id).join("references")
}

/// Runs a sandbox command through the package supplies; this trait lets tests replace them.
#[async_trait(?Send)]
pub trait SupplyRunner {
    async fn run(
        &self,
        box_: &Sandbox,
        command: &[String],
        timeout: f64,
        log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError>;
}

#[async_trait(?Send)]
impl SupplyRunner for Supplies {
    async fn run(
        &self,
        box_: &Sandbox,
        command: &[String],
        timeout: f64,
        log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        // The inherent method, not this trait method.
        Supplies::run(self, box_.clone(), command, timeout, log, cancel).await
    }
}

pub type Sleep = Rc<dyn Fn(f64) -> Pin<Box<dyn Future<Output = ()>>>>;

/// An error of the gate. Python lets `GitError`, `SandboxUnavailable` and OS errors from this module propagate.
#[derive(Debug, thiserror::Error)]
pub enum GateError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Supplies(#[from] SuppliesError),
    #[error(transparent)]
    Regex(#[from] fancy_regex::Error),
    #[error(transparent)]
    Glob(#[from] glob::PatternError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

pub struct Gate {
    pub workspaces: Rc<Workspaces>,
    pub artifacts: PathBuf,
    pub builds: Rc<Semaphore>,
    pub limits: Limits,
    pub supplies: Rc<dyn SupplyRunner>,
    pub sleep: Sleep,
    /// When set, `judge` stores its report as the task's latest validation row, as `office._validate` does.
    pub store: Option<Rc<TaskStore>>,
}

impl Gate {
    pub fn new(
        workspaces: Rc<Workspaces>,
        artifacts: impl Into<PathBuf>,
        builds: Rc<Semaphore>,
        limits: Limits,
        supplies: Rc<dyn SupplyRunner>,
        sleep: Option<Sleep>,
    ) -> Self {
        let sleep = sleep.unwrap_or_else(|| {
            Rc::new(|seconds: f64| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
                })
            })
        });
        Self {
            workspaces,
            artifacts: artifacts.into(),
            builds,
            limits,
            supplies,
            sleep,
            store: None,
        }
    }

    pub fn with_store(mut self, store: Rc<TaskStore>) -> Self {
        self.store = Some(store);
        self
    }

    pub fn folder(&self, task: &Task, attempt_id: &str) -> PathBuf {
        self.artifacts
            .join(&task.job_id)
            .join(&task.id)
            .join(attempt_id)
    }

    async fn wait(&self, seconds: f64) {
        (self.sleep)(seconds).await;
    }

    /// Commit the change if it is allowed, check it in a fresh checkout and keep the evidence.
    pub async fn judge(
        &self,
        job: &Job,
        task: &Task,
        attempt_id: &str,
        author: Option<&Author>,
        cancel: CancellationToken,
    ) -> Result<ValidationReport, GateError> {
        let contract = task.contract.clone();
        let github = job.github;
        let message = move |paths: &[String]| {
            let text = conventions::subject(&contract, paths);
            if github {
                conventions::harmless(&text)
            } else {
                text
            }
        };
        let (commit, changes, violations, tooling) = self
            .workspaces
            .capture(&job.id, &task.id, &task.contract, message, author)
            .await?;
        let mut report = ValidationReport {
            passed: false,
            commit: commit.clone(),
            violations,
            commands: Vec::new(),
            changed_paths: changes.iter().map(|change| change.path.clone()).collect(),
            needs_review: tooling,
            fingerprint: String::new(),
            patch_path: None,
        };
        let mut judged: Option<String> = if report.violations.is_empty() {
            commit.clone()
        } else {
            None
        };
        if report.violations.is_empty() && commit.is_none() {
            if task.contract.kind == TaskKind::Test {
                // it may find everything in order, but the checks have to say so as well
                judged = Some(self.workspaces.head(&job.id, None).await?);
            } else {
                report.violations.push(Violation {
                    path: String::new(),
                    rule: "nothing was changed".to_string(),
                });
            }
        }
        if commit.as_deref().is_some_and(|commit| !commit.is_empty())
            && report.violations.is_empty()
        {
            let folder = self.folder(task, attempt_id);
            fs::create_dir_all(&folder)?;
            let patch = folder.join("change.patch");
            let bytes = self.patch_bytes(&job.id, &task.id).await?;
            fs::write(&patch, &bytes)?;
            report.patch_path = Some(patch.to_string_lossy().into_owned());
            if MARKER.is_match(&compat::decode_surrogate(&bytes)) {
                report.violations.push(Violation {
                    path: String::new(),
                    rule: "unresolved merge conflict markers".to_string(),
                });
            }
        }
        if let Some(judged) = judged.filter(|commit| !commit.is_empty()) {
            let name = format!("check-{attempt_id}");
            let (commands, missing) = self.check(job, task, &judged, &name, cancel).await?;
            report.commands = commands;
            report.violations.extend(missing);
        }
        report.passed =
            report.violations.is_empty() && report.commands.iter().all(|result| result.passed);
        report.fingerprint = self.fingerprint(&job.id, &task.id, &report).await?;
        if let Some(store) = &self.store {
            store.record_validation(&task.id, attempt_id, &report)?;
        }
        Ok(report)
    }

    async fn patch_bytes(&self, job_id: &str, name: &str) -> Result<Vec<u8>, GitError> {
        let spec = format!(
            "{}...{}",
            Workspaces::branch(job_id, None),
            Workspaces::branch(job_id, Some(name))
        );
        let repo = self.workspaces.repo(job_id);
        git_raw_command(
            &[
                "--git-dir=.",
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                &spec,
            ],
            &repo,
            Some(&[0]),
            None,
        )
        .await
    }

    /// Run the contract's commands on a commit. Stops at the first failure.
    pub async fn check(
        &self,
        job: &Job,
        task: &Task,
        commit: &str,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<(Vec<CommandResult>, Vec<Violation>), GateError> {
        let tree = self.workspaces.checkout(&job.id, name, commit).await?;
        let mut cleanup = CheckoutCleanup {
            workspaces: Rc::clone(&self.workspaces),
            job_id: job.id.clone(),
            name: name.to_string(),
            armed: true,
        };
        let outcome: Result<(Vec<CommandResult>, Vec<Violation>), GateError> = async {
            let mut missing: Vec<Violation> = Vec::new();
            for path in &task.contract.required_artifacts {
                if !any_glob(&tree, path)? {
                    missing.push(Violation {
                        path: path.clone(),
                        rule: "required file is missing".to_string(),
                    });
                }
            }
            let mut results: Vec<CommandResult> = Vec::new();
            if missing.is_empty() {
                for command in &task.contract.validation {
                    let result = self.run(job, &tree, command, cancel.clone()).await?;
                    let passed = result.passed;
                    results.push(result);
                    if !passed {
                        break;
                    }
                }
            }
            Ok((results, missing))
        }
        .await;
        let removed = self.workspaces.remove(&job.id, name).await;
        cleanup.armed = false;
        removed?;
        outcome
    }

    pub async fn run(
        &self,
        job: &Job,
        tree: &Path,
        command: &ValidationCommand,
        cancel: CancellationToken,
    ) -> Result<CommandResult, GateError> {
        let near = place(&self.workspaces.root, &job.id);
        let mut readonly: OrderedMap<PathBuf> = OrderedMap::new();
        if near.is_dir() {
            readonly.insert(INSIDE.to_string(), near);
        }
        let box_ = Sandbox {
            workspace: tree.to_path_buf(),
            writable: true,
            git_dir: Some(self.workspaces.repo(&job.id)),
            tools: job.tools.clone(),
            readonly,
            limits: self.limits.clone(),
            ..Sandbox::default()
        };
        let started = Instant::now();
        let mut done: Option<Completed> = None;
        let mut pauses: Vec<Option<u64>> = OFFLINE.iter().map(|pause| Some(*pause)).collect();
        pauses.push(None);
        for pause in pauses {
            if cancel.is_cancelled() {
                done = Some(cancelled_completed(started));
                break;
            }
            {
                let _permit = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        done = Some(cancelled_completed(started));
                        break;
                    }
                    permit = self.builds.acquire() => {
                        permit.expect("build semaphore is never closed")
                    }
                };
                let result = self
                    .supplies
                    .run(
                        &box_,
                        &["bash".to_string(), "-c".to_string(), command.run.clone()],
                        command.timeout as f64,
                        None,
                        cancel.clone(),
                    )
                    .await?;
                done = Some(result);
            }
            let current = done.as_ref().expect("a result was stored");
            if current.exit_code == 0 || current.unreachable.is_empty() || pause.is_none() {
                break;
            }
            let pause = pause.expect("pause is Some here");
            log::warn!(
                "{} cannot be reached; the check is repeated in {} s",
                current.unreachable.join(", "),
                pause
            );
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    done = Some(cancelled_completed(started));
                    break;
                }
                _ = self.wait(pause as f64) => {}
            }
        }
        let done = done.expect("the loop always stores a result");
        let mut output = redact(&done.output);
        let mut passed = done.exit_code == 0;
        if passed {
            if let Some(pattern) = &command.must_match {
                if !matches_pattern(pattern, &done.output)? {
                    passed = false;
                    output += &format!(
                        "\n[the output does not contain the required evidence: {pattern}]"
                    );
                }
            }
        }
        if done.timed_out {
            output += &format!("\n[stopped after {}s]", command.timeout);
        }
        Ok(CommandResult {
            run: redact(&command.run),
            exit_code: done.exit_code,
            passed,
            seconds: done.seconds,
            output_tail: tail_chars(&output, TAIL),
        })
    }

    /// Equal for two attempts that left the same files and failed in the same way.
    pub async fn fingerprint(
        &self,
        job_id: &str,
        name: &str,
        report: &ValidationReport,
    ) -> Result<String, GateError> {
        let planted = report.violations.iter().any(|violation| {
            violation.path.ends_with(".git") || violation.rule.contains("repository")
        });
        let tree = if planted {
            "planted".to_string()
        } else {
            self.workspaces.fingerprint(job_id, name).await?
        };
        let mut failures: Vec<String> = report
            .violations
            .iter()
            .map(|violation| format!("{}:{}", violation.path, violation.rule))
            .collect();
        failures.extend(
            report
                .commands
                .iter()
                .filter(|command| !command.passed)
                .map(|command| {
                    format!(
                        "{}:{}",
                        command.run,
                        NOISE.replace_all(&command.output_tail, "")
                    )
                }),
        );
        let mut parts = Vec::with_capacity(failures.len() + 1);
        parts.push(tree);
        parts.extend(failures);
        let joined = parts.join("\0");
        let digest = Sha256::digest(joined.as_bytes());
        Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
    }
}

fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        text.to_string()
    } else {
        text.chars().skip(count - limit).collect()
    }
}

struct CheckoutCleanup {
    workspaces: Rc<Workspaces>,
    job_id: String,
    name: String,
    armed: bool,
}

impl Drop for CheckoutCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            let workspaces = Rc::clone(&self.workspaces);
            let job_id = self.job_id.clone();
            let name = self.name.clone();
            tokio::task::spawn_local(async move {
                let _ = workspaces.remove(&job_id, &name).await;
            });
        }
    }
}

fn cancelled_completed(started: Instant) -> Completed {
    let seconds = compat::round_half_even(started.elapsed().as_secs_f64() * 100.0) as f64 / 100.0;
    Completed {
        exit_code: -9,
        output: String::new(),
        seconds,
        timed_out: false,
        truncated: false,
        unreachable: Vec::new(),
    }
}

fn matches_pattern(pattern: &str, text: &str) -> Result<bool, fancy_regex::Error> {
    let regex = FancyRegex::new(&python_pattern(pattern))?;
    regex.is_match(text)
}

/// Python's `$` also matches just before a final newline, while fancy-regex's `$` matches only the end. Rewrite
/// non-multiline anchors to the same assertion without changing what lookarounds see.
fn python_pattern(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut multiline: Vec<bool> = vec![false];
    let mut ignore_space: Vec<bool> = vec![false];
    let mut in_class = false;
    let mut class_first = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_class {
            i += 1;
            if c == '\\' {
                out.push(c);
                if i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                }
                class_first = false;
            } else if c == '[' {
                out.push_str("\\[");
                class_first = false;
            } else {
                out.push(c);
                if class_first {
                    if c == ']' {
                        class_first = false;
                    } else if c != '^' {
                        class_first = false;
                    }
                } else if c == ']' {
                    in_class = false;
                }
            }
            continue;
        }
        if c == '\\' {
            out.push(c);
            i += 1;
            if i < chars.len() {
                if chars[i] == 'Z' {
                    out.push('z');
                } else {
                    out.push(chars[i]);
                }
                i += 1;
            }
            continue;
        }
        if c == '[' {
            in_class = true;
            class_first = true;
            out.push(c);
            i += 1;
            continue;
        }
        if *ignore_space.last().expect("flag frame") && c == '#' {
            while i < chars.len() {
                let ch = chars[i];
                out.push(ch);
                i += 1;
                if ch == '\n' {
                    break;
                }
            }
            continue;
        }
        if c == '(' {
            if i + 2 < chars.len() && chars[i + 1] == '?' && chars[i + 2] == '#' {
                while i < chars.len() {
                    let ch = chars[i];
                    out.push(ch);
                    i += 1;
                    if ch == ')' {
                        break;
                    }
                }
                continue;
            }
            if i + 1 < chars.len() && chars[i + 1] == '?' {
                let mut j = i + 2;
                let mut neg = false;
                let mut found = false;
                let mut valid = true;
                let mut multi = *multiline.last().expect("flag frame");
                let mut space = *ignore_space.last().expect("flag frame");
                while j < chars.len() {
                    match chars[j] {
                        '-' => {
                            if neg {
                                valid = false;
                                break;
                            }
                            neg = true;
                            j += 1;
                        }
                        'i' | 's' | 'U' | 'a' | 'u' | 'L' => {
                            found = true;
                            j += 1;
                        }
                        'm' => {
                            multi = !neg;
                            found = true;
                            j += 1;
                        }
                        'x' => {
                            space = !neg;
                            found = true;
                            j += 1;
                        }
                        ':' | ')' => break,
                        _ => {
                            valid = false;
                            break;
                        }
                    }
                }
                if valid
                    && found
                    && j < chars.len()
                    && (chars[j] == ':' || chars[j] == ')')
                {
                    for ch in &chars[i..=j] {
                        out.push(*ch);
                    }
                    i = j + 1;
                    if chars[j] == ':' {
                        multiline.push(multi);
                        ignore_space.push(space);
                    } else {
                        *multiline.last_mut().expect("flag frame") = multi;
                        *ignore_space.last_mut().expect("flag frame") = space;
                    }
                    continue;
                }
            }
            multiline.push(*multiline.last().expect("flag frame"));
            ignore_space.push(*ignore_space.last().expect("flag frame"));
            out.push(c);
            i += 1;
            continue;
        }
        if c == ')' {
            if multiline.len() > 1 {
                multiline.pop();
                ignore_space.pop();
            }
            out.push(c);
            i += 1;
            continue;
        }
        if c == '$' {
            if *multiline.last().expect("flag frame") {
                out.push('$');
            } else {
                out.push_str("(?=\\n?\\z)");
            }
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

enum GlobPart {
    Recursive,
    Parent,
    Directory,
    Named(glob::Pattern),
}

fn glob_component(part: &str) -> String {
    let chars: Vec<char> = part.chars().collect();
    let mut out = String::with_capacity(part.len());
    let mut i = 0;
    let mut in_class = false;
    let mut star = false;
    while i < chars.len() {
        let c = chars[i];
        if in_class {
            out.push(c);
            if c == ']' {
                in_class = false;
            }
            star = false;
        } else if c == '[' {
            if chars[i + 1..].contains(&']') {
                in_class = true;
                out.push(c);
            } else {
                out.push_str("[[]");
            }
            star = false;
        } else if c == '*' {
            // Python glob treats an embedded `**` like `*`; glob::Pattern rejects it.
            if !star {
                out.push('*');
            }
            star = true;
        } else {
            out.push(c);
            star = false;
        }
        i += 1;
    }
    out
}

fn any_glob(tree: &Path, pattern: &str) -> Result<bool, GateError> {
    let mut parts = pattern
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(|part| match part {
            "**" => Ok(GlobPart::Recursive),
            ".." => Ok(GlobPart::Parent),
            _ => Ok(GlobPart::Named(glob::Pattern::new(&glob_component(part))?)),
        })
        .collect::<Result<Vec<GlobPart>, GateError>>()?;
    if parts.is_empty() {
        return Ok(false);
    }
    if pattern.ends_with('/') {
        parts.push(GlobPart::Directory);
    }
    let root = fs::canonicalize(tree).unwrap_or_else(|_| tree.to_path_buf());
    Ok(glob_matches(&root, tree, &parts))
}

fn inside(root: &Path, path: &Path) -> bool {
    fs::canonicalize(path)
        .map(|resolved| resolved.starts_with(root))
        .unwrap_or(false)
}

fn glob_matches(root: &Path, base: &Path, parts: &[GlobPart]) -> bool {
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    let Some((first, rest)) = parts.split_first() else {
        return fs::symlink_metadata(base).is_ok() && inside(root, base);
    };
    if !inside(root, base) {
        return false;
    }
    match first {
        GlobPart::Recursive => {
            if glob_matches(root, base, rest) {
                return true;
            }
            let Ok(entries) = fs::read_dir(base) else {
                return false;
            };
            for entry in entries.flatten() {
                if entry
                    .file_type()
                    .map(|kind| kind.is_dir())
                    .unwrap_or(false)
                    && glob_matches(root, &entry.path(), parts)
                {
                    return true;
                }
            }
            false
        }
        GlobPart::Parent => glob_matches(root, &base.join(".."), rest),
        GlobPart::Directory => {
            rest.is_empty()
                && fs::metadata(base)
                    .map(|meta| meta.is_dir())
                    .unwrap_or(false)
        }
        GlobPart::Named(pattern) => {
            let Ok(entries) = fs::read_dir(base) else {
                return false;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if !pattern.matches_with(name, options) {
                    continue;
                }
                if rest.is_empty() {
                    if inside(root, &entry.path()) {
                        return true;
                    }
                    continue;
                }
                if entry.path().is_dir() && glob_matches(root, &entry.path(), rest) {
                    return true;
                }
            }
            false
        }
    }
}
