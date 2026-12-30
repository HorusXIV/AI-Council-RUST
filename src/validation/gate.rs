//! Python module: `validation/gate.py`.

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use fancy_regex::Regex as FancyRegex;
use regex::{Regex, RegexBuilder};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::config::OrderedMap;
use crate::conventions;
use crate::models::{
    Author, CommandResult, Job, Task, TaskKind, ValidationCommand, ValidationReport, Violation,
};
use crate::security::protected::redact;
use crate::security::sandbox::{Completed, Limits, Sandbox, SandboxUnavailable};
use crate::workspace::{GitError, Workspaces};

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

// The reference imports these from `references.py`, which is not ported yet.
const INSIDE: &str = "/references";

fn place(worktrees: &Path, job_id: &str) -> PathBuf {
    worktrees.join(job_id).join("references")
}

/// Runs a sandbox command through the package supplies. `security/supplies.py` is not ported yet, so the gate takes
/// the one operation it needs as a trait that the supplies module can implement later.
#[async_trait(?Send)]
pub trait SupplyRunner {
    async fn run(
        &self,
        box_: &Sandbox,
        command: &[String],
        timeout: f64,
        log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SandboxUnavailable>;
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
    Sandbox(#[from] SandboxUnavailable),
    #[error(transparent)]
    Regex(#[from] fancy_regex::Error),
    #[error(transparent)]
    Glob(#[from] glob::PatternError),
}

pub struct Gate {
    pub workspaces: Rc<Workspaces>,
    pub artifacts: PathBuf,
    pub builds: Rc<Semaphore>,
    pub limits: Limits,
    pub supplies: Rc<dyn SupplyRunner>,
    pub sleep: Sleep,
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
        }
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
            let text = self.workspaces.patch(&job.id, &task.id).await?;
            fs::write(&patch, text.as_bytes())?;
            report.patch_path = Some(patch.to_string_lossy().into_owned());
            if MARKER.is_match(&text) {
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
        Ok(report)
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
        let mut done: Option<Completed> = None;
        let mut pauses: Vec<Option<u64>> = OFFLINE.iter().map(|pause| Some(*pause)).collect();
        pauses.push(None);
        for pause in pauses {
            {
                let _permit = self
                    .builds
                    .acquire()
                    .await
                    .expect("build semaphore is never closed");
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
            self.wait(pause as f64).await;
        }
        let done = done.expect("the loop always stores a result");
        let mut output = redact(&done.output);
        let mut passed = done.exit_code == 0;
        if passed {
            if let Some(pattern) = &command.must_match {
                let regex = FancyRegex::new(pattern)?;
                if !regex.is_match(&done.output)? {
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

fn any_glob(tree: &Path, pattern: &str) -> Result<bool, GateError> {
    let escaped = glob::Pattern::escape(&tree.to_string_lossy());
    let full = format!("{escaped}/{pattern}");
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    let mut found = glob::glob_with(&full, options)?;
    Ok(found.any(|entry| entry.is_ok()))
}
