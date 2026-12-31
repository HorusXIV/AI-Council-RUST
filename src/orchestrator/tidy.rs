//! Python module: `orchestrator/tidy.py`.
//!
//! Removes the clones, worktrees and conversations of jobs that ended long ago. A result that is nowhere else stays
//! until the person takes it or cancels the job; what is known about a job, its patches and its reports always stay.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;

use crate::db::{Database, DbError, EventAt};
use crate::workspace::Workspaces;

/// Ended, quiet since then, and the result was delivered, merged, rejected or cancelled, or there is none.
const OVER: &str = r#"
SELECT j.id, j.state, j.base_commit,
  EXISTS (SELECT 1 FROM events WHERE job_id = j.id AND kind = 'job.delivered') AS delivered,
  EXISTS (SELECT 1 FROM events WHERE job_id = j.id AND kind = 'job.merged') AS merged,
  EXISTS (SELECT 1 FROM pull_requests WHERE job_id = j.id AND state IN ('merged', 'closed')) AS pull_over,
  EXISTS (
    SELECT 1 FROM tasks t WHERE t.job_id = j.id AND t.state = 'COMPLETED'
      AND json_extract(t.contract, '$.kind') IN ('implement', 'test', 'document')
  ) AS work_done
FROM jobs j
WHERE j.state IN ('FINISHED', 'CANCELLED')
  AND (SELECT max(at) FROM events WHERE job_id = j.id) < ?
ORDER BY j.created_at
"#;

#[derive(Debug, thiserror::Error)]
pub enum TidyError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("{0}")]
    Invalid(String),
}

/// Removes what jobs left that were over before this time, and returns the jobs of which something was there.
pub fn tidy_up(
    db: &Database,
    worktrees: &Path,
    homes: &Path,
    before: f64,
) -> Result<Vec<String>, TidyError> {
    let mut done = Vec::new();
    for row in db.all(OVER, &[&before])? {
        let job_id: String = row.get("id");
        let state: String = row.get("state");
        let delivered = row.get::<i64>("delivered") != 0;
        let merged = row.get::<i64>("merged") != 0;
        let pull_over = row.get::<i64>("pull_over") != 0;
        if state != "CANCELLED" && !delivered && !pull_over {
            let work_done = row.get::<i64>("work_done") != 0;
            let base: String = row.get("base_commit");
            let commits = integration_commits(worktrees, &job_id, &base)
                .unwrap_or(if work_done { 1 } else { 0 });
            if merged || commits > 0 {
                // a result is there and nobody has taken it yet
                continue;
            }
        }
        let tasks = db.all("SELECT id FROM tasks WHERE job_id = ?", &[&job_id])?;
        let mut folders: Vec<PathBuf> = vec![worktrees.join(&job_id)];
        for task in &tasks {
            let task_id: String = task.get("id");
            folders.push(homes.join(task_id));
        }
        let mut found: Vec<PathBuf> = Vec::new();
        let mut unreadable = false;
        for folder in folders {
            match fs::symlink_metadata(&folder) {
                Ok(meta) if meta.is_dir() => found.push(folder),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    log::warn!("{} could not be checked: {error}", folder.display());
                    unreadable = true;
                }
            }
        }
        if unreadable {
            continue;
        }
        if !found.is_empty() {
            for folder in &found {
                remove(folder)?;
            }
            db.event(
                "job.tidied",
                EventAt {
                    job: Some(job_id.clone()),
                    task: None,
                    agent: None,
                },
                json!({}),
            )?;
            done.push(job_id);
        }
    }
    Ok(done)
}

/// Commits on the integration branch beyond `base`, if this is an office repository; None if it is not.
fn integration_commits(worktrees: &Path, job_id: &str, base: &str) -> Option<i64> {
    let repo = worktrees.join(job_id).join("repo.git");
    if !repo.join("HEAD").exists() {
        return None;
    }
    let branch = Workspaces::branch(job_id, None);
    let range = if base.is_empty() {
        format!("refs/heads/{branch}")
    } else {
        format!("{base}..refs/heads/{branch}")
    };
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let output = Command::new("git")
        .arg(format!("--git-dir={}", repo.to_string_lossy()))
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "safe.bareRepository=explicit",
            "rev-list",
            "--count",
            &range,
        ])
        .env_clear()
        .env("PATH", path)
        .env("HOME", "/nonexistent")
        .env("LC_ALL", "C.UTF-8")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null())
        .output();
    let output = match output {
        Ok(output) if output.status.success() => output,
        // a real repository that cannot be read must not lose its result
        _ => return Some(1),
    };
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<i64>()
        .ok()
        .or(Some(1))
}

fn office_folder(folder: &Path) -> bool {
    let Some(name) = folder.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let mut chars = name.chars();
    if !matches!(chars.next(), Some('j') | Some('t')) {
        return false;
    }
    if chars.next() != Some('-') {
        return false;
    }
    let rest: Vec<char> = chars.collect();
    !rest.is_empty()
        && rest
            .iter()
            .all(|ch| matches!(ch, '0'..='9' | 'a'..='f'))
}

fn unlock_dirs(folder: &Path) -> std::io::Result<()> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let inner = entry.path();
        let meta = fs::symlink_metadata(&inner)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o700))?;
        unlock_dirs(&inner)?;
    }
    Ok(())
}

fn remove(folder: &Path) -> Result<(), TidyError> {
    if !office_folder(folder) {
        // only our own ids, never a path from somewhere else
        return Err(TidyError::Invalid(format!(
            "not a folder of the office: {}",
            folder.display()
        )));
    }
    let outcome = (|| -> std::io::Result<()> {
        // an agent can take away its own right to look into a folder or to change it
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
        unlock_dirs(folder)?;
        fs::remove_dir_all(folder)
    })();
    if let Err(error) = outcome {
        log::warn!("{} could not be removed: {error}", folder.display());
    }
    Ok(())
}
