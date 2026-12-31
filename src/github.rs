//! Python module: `github.py`.
//!
//! GitHub, through the official `gh` program and the person's own login.
//!
//! Only `gh api` is used, with the documented REST endpoints, so nothing depends on how other commands print their results.
//! The program runs on the host, in an empty folder instead of a repository, and never sees code from a project. The token
//! stays inside `gh`.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::compat;

pub const API: &str = "2026-03-10";

pub const COPILOT_RUN: &str = "copilot-pull-request-reviewer"; // the name GitHub gives to the check run of a review

static COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").expect("comment pattern"));
static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"</?(?:a|br|details|div|img|p|picture|source|span|strong|sub|summary|sup)\b[^>]*>")
        .expect("tag pattern")
});
static NEWLINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\n\s*").expect("newline pattern"));
static HTTP_STATUS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(HTTP (\d{3})\)").expect("status pattern"));

/// The words of a review without the HTML around them. What a person has to unfold can matter as well.
pub fn words(body: Option<&str>) -> String {
    let text = body.unwrap_or("");
    let text = COMMENT.replace_all(text, "");
    let text = TAG.replace_all(&text, "");
    let text = NEWLINE.replace_all(&text, "\n");
    text.trim().to_string()
}

/// GitHub marks a refusal like any other review, so only its words tell.
pub fn refused(review: &Value) -> bool {
    words(review.get("body").and_then(Value::as_str)).starts_with("Copilot was unable to review")
}

pub fn failure(out: &[u8], err: &[u8]) -> GitHubError {
    let stderr = String::from_utf8_lossy(err).trim().to_string();
    let status = HTTP_STATUS
        .captures(&stderr)
        .and_then(|found| found.get(1))
        .and_then(|matched| matched.as_str().parse::<u16>().ok());
    let mut text = stderr;
    if let Ok(Value::Object(answer)) = serde_json::from_slice::<Value>(out) {
        if let Some(Value::String(message)) = answer.get("message") {
            let mut parts = vec![message.clone()];
            match answer.get("errors") {
                Some(Value::Array(entries)) => {
                    for entry in entries {
                        match entry {
                            Value::String(entry) => parts.push(entry.clone()),
                            Value::Object(obj) => {
                                if let Some(message) = obj.get("message") {
                                    if is_truthy(message) {
                                        parts.push(python_str(message));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Some(Value::Object(entries)) => {
                    parts.extend(entries.keys().cloned());
                }
                _ => {}
            }
            text = parts.join("; ");
        }
    }
    GitHubError::new(text, status)
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().map(|number| number != 0.0).unwrap_or(true),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(value) => value.clone(),
        Value::Number(value) => value.to_string(),
        other => other.to_string(),
    }
}

fn missing(key: &str) -> GitHubError {
    GitHubError::new(format!("missing field {key}"), None)
}

fn required_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, GitHubError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| missing(key))
}

fn required_i64(value: &Value, key: &str) -> Result<i64, GitHubError> {
    value
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| missing(key))
}

fn optional_i64(value: Option<&Value>) -> Result<Option<i64>, GitHubError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| GitHubError::new("expected an integer", None)),
    }
}

fn array_field<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn _pull(data: &Value) -> Result<PullRequest, GitHubError> {
    let head = data.get("head").ok_or_else(|| missing("head"))?;
    let base = data.get("base").ok_or_else(|| missing("base"))?;
    let source = head.get("repo").filter(|repo| !repo.is_null());
    let own = match source {
        Some(source) => {
            let source_id = source.get("id").and_then(Value::as_i64);
            let base_id = base
                .get("repo")
                .and_then(|repo| repo.get("id"))
                .and_then(Value::as_i64);
            source_id.is_some() && source_id == base_id
        }
        None => false,
    };
    let mergeable = match data.get("mergeable") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(other) => Some(is_truthy(other)),
    };
    Ok(PullRequest {
        number: required_i64(data, "number")?,
        url: required_str(data, "html_url")?.to_string(),
        open: required_str(data, "state")? == "open",
        merged: data.get("merged_at").is_some_and(|value| !value.is_null()),
        head: required_str(head, "sha")?.to_string(),
        branch: required_str(head, "ref")?.to_string(),
        base: required_str(base, "ref")?.to_string(),
        own,
        mergeable,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct GitHubError {
    pub message: String,
    pub status: Option<u16>,
}

impl GitHubError {
    pub fn new(message: impl Into<String>, status: Option<u16>) -> Self {
        Self {
            message: message.into(),
            status,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequest {
    pub number: i64,
    pub url: String, // for the browser
    pub open: bool,
    pub merged: bool,
    pub head: String, // the commit at the end of its branch
    pub branch: String,
    pub base: String,            // the branch into which it is merged
    pub own: bool,               // its branch is in the same repository, not in a fork
    pub mergeable: Option<bool>, // None while GitHub is still finding out
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    pub id: i64,
    pub url: String,
    pub path: String,
    #[serde(default)]
    pub line: Option<i64>,
    pub body: String,
    #[serde(default)]
    pub severity: Option<String>, // low, medium, high
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    #[serde(default)]
    pub refused: bool, // Copilot only wrote why it did not review anything, for example because credits are used up
    pub body: String, // what it says as a whole, without HTML and without the parts that are folded away
    pub comments: Vec<Comment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Checks {
    None,
    Running,
    Passed,
    Failed,
}

impl Checks {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

impl std::fmt::Display for Checks {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// `repo` is always "owner/name".
#[derive(Clone, Debug, PartialEq)]
pub struct GitHub {
    pub program: String,
    pub timeout: f64,
}

impl Default for GitHub {
    fn default() -> Self {
        Self {
            program: "gh".to_string(),
            timeout: 60.0,
        }
    }
}

impl GitHub {
    pub fn new(program: impl Into<String>, timeout: f64) -> Self {
        Self {
            program: program.into(),
            timeout,
        }
    }

    pub async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        pages: bool,
    ) -> Result<Value, GitHubError> {
        let mut command = Command::new(&self.program);
        command
            .arg("api")
            .arg("--hostname")
            .arg("github.com")
            .arg("--method")
            .arg(method)
            .arg("-H")
            .arg("Accept: application/vnd.github+json")
            .arg("-H")
            .arg(format!("X-GitHub-Api-Version: {API}"));
        if body.is_some() {
            command.arg("--input").arg("-");
        }
        if pages {
            command.arg("--paginate").arg("--slurp");
        }
        command.arg(path);
        command
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1")
            .stdin(if body.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let data = body.map(|body| compat::json_dumps(&body).into_bytes());
        let folder =
            tempfile::tempdir().map_err(|error| GitHubError::new(error.to_string(), None))?;
        command.current_dir(folder.path());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(GitHubError::new(
                    "install the GitHub program `gh`, then run `gh auth login`",
                    None,
                ));
            }
            Err(error) => return Err(GitHubError::new(error.to_string(), None)),
        };
        let mut stdin = child.stdin.take();
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let communicate = async {
            let write = async {
                if let Some(mut pipe) = stdin.take() {
                    if let Some(bytes) = &data {
                        let _ = pipe.write_all(bytes).await;
                    }
                    let _ = pipe.shutdown().await;
                }
            };
            let mut out = Vec::new();
            let mut err = Vec::new();
            let (_, out_result, err_result, status_result) = tokio::join!(
                write,
                stdout.read_to_end(&mut out),
                stderr.read_to_end(&mut err),
                child.wait()
            );
            out_result?;
            err_result?;
            let status = status_result?;
            Ok::<_, std::io::Error>((status, out, err))
        };
        let result =
            tokio::time::timeout(Duration::from_secs_f64(self.timeout.max(0.0)), communicate).await;
        let (status, out, err) = match result {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => return Err(GitHubError::new(error.to_string(), None)),
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(GitHubError::new(
                    format!("gh did not answer within {} seconds", self.timeout),
                    None,
                ));
            }
        };
        drop(folder);
        if status.code() == Some(4) {
            return Err(GitHubError::new(
                "you are not logged in to GitHub; run `gh auth login` first",
                None,
            ));
        }
        if !status.success() {
            return Err(failure(&out, &err));
        }
        if out.iter().all(|byte| byte.is_ascii_whitespace()) {
            return Ok(Value::Null);
        }
        let answer: Value = serde_json::from_slice(&out)
            .map_err(|error| GitHubError::new(error.to_string(), None))?;
        if !pages {
            return Ok(answer);
        }
        let mut flat = Vec::new();
        if let Value::Array(pages) = answer {
            for page in pages {
                match page {
                    Value::Array(items) => flat.extend(items),
                    other => flat.push(other),
                }
            }
            Ok(Value::Array(flat))
        } else {
            Ok(Value::Null)
        }
    }

    /// GET user: the name of the person on GitHub.
    pub async fn login(&self) -> Result<String, GitHubError> {
        let found = self.call("GET", "user", None, false).await?;
        Ok(required_str(&found, "login")?.to_string())
    }

    /// GET repos/{repo}: `permissions.push`. False if the field is missing.
    pub async fn may_push(&self, repo: &str) -> Result<bool, GitHubError> {
        let found = self
            .call("GET", &format!("repos/{repo}"), None, false)
            .await?;
        Ok(found
            .get("permissions")
            .filter(|value| is_truthy(value))
            .and_then(|permissions| permissions.get("push"))
            .is_some_and(is_truthy))
    }

    /// The newest pull request from this branch of the same repository, open or not.
    /// GET repos/{repo}/pulls?state=all&head={owner}:{branch}, newest first; special characters are percent-encoded.
    pub async fn find(&self, repo: &str, branch: &str) -> Result<Option<PullRequest>, GitHubError> {
        let owner = repo.split('/').next().unwrap_or("");
        let query = format!(
            "state=all&head={}",
            query_encode(&format!("{owner}:{branch}"))
        );
        let found = self
            .call("GET", &format!("repos/{repo}/pulls?{query}"), None, false)
            .await?;
        match items(&found).first() {
            Some(first) => Ok(Some(_pull(first)?)),
            None => Ok(None),
        }
    }

    /// Whether a commit belongs to a branch as it is on GitHub now. GET repos/{repo}/compare/{branch}...{commit}:
    /// `ahead_by` counts what the branch does not have. Status 404: GitHub does not know one of them.
    pub async fn contains(
        &self,
        repo: &str,
        branch: &str,
        commit: &str,
    ) -> Result<bool, GitHubError> {
        let path = format!(
            "repos/{repo}/compare/{}...{commit}?per_page=1",
            compat::percent_encode(branch, "")
        );
        let found = match self.call("GET", &path, None, false).await {
            Ok(found) => found,
            Err(error) if error.status == Some(404) => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(found.get("ahead_by").and_then(Value::as_i64) == Some(0))
    }

    /// POST repos/{repo}/pulls
    pub async fn open(
        &self,
        repo: &str,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, GitHubError> {
        let found = self
            .call(
                "POST",
                &format!("repos/{repo}/pulls"),
                Some(json!({
                    "head": branch,
                    "base": base,
                    "title": title,
                    "body": body,
                })),
                false,
            )
            .await?;
        _pull(&found)
    }

    /// GET repos/{repo}/pulls/{number}. Lists do not contain `merged`, but `merged_at` is null if it is not.
    pub async fn look(&self, repo: &str, number: i64) -> Result<PullRequest, GitHubError> {
        let found = self
            .call("GET", &format!("repos/{repo}/pulls/{number}"), None, false)
            .await?;
        _pull(&found)
    }

    /// What the checks on GitHub say about a commit, and the names of those that failed, sorted.
    ///
    /// Both kinds count: GET repos/{repo}/commits/{commit}/check-runs (pages of {"check_runs": [{"name", "status",
    /// "conclusion"}]}; finished if status is "completed"; good conclusions are success, neutral and skipped), and
    /// GET repos/{repo}/commits/{commit}/status (pages of {"statuses": [{"context", "state"}]}; state is pending,
    /// success, failure or error; anything else counts as not finished). Copilot's review is a check run as well, but
    /// not a check of the project: it is left out, or a review that failed could never be done without. FAILED as soon
    /// as one failed, else RUNNING if one is not finished, else PASSED, or NONE if there is none at all.
    pub async fn checks(
        &self,
        repo: &str,
        commit: &str,
    ) -> Result<(Checks, Vec<String>), GitHubError> {
        let mut failed = Vec::new();
        let mut running = false;
        let mut count = 0usize;
        let pages = self
            .call(
                "GET",
                &format!("repos/{repo}/commits/{commit}/check-runs?per_page=100"),
                None,
                true,
            )
            .await?;
        for page in items(&pages) {
            for run in array_field(page, "check_runs") {
                let name = required_str(run, "name")?;
                if name == COPILOT_RUN {
                    continue;
                }
                count += 1;
                if required_str(run, "status")? != "completed" {
                    running = true;
                } else if !matches!(
                    run.get("conclusion").and_then(Value::as_str),
                    Some("success" | "neutral" | "skipped")
                ) {
                    failed.push(name.to_string());
                }
            }
        }
        let pages = self
            .call(
                "GET",
                &format!("repos/{repo}/commits/{commit}/status?per_page=100"),
                None,
                true,
            )
            .await?;
        for page in items(&pages) {
            for item in array_field(page, "statuses") {
                count += 1;
                let state = required_str(item, "state")?;
                if state == "failure" || state == "error" {
                    failed.push(required_str(item, "context")?.to_string());
                } else if state != "success" {
                    running = true;
                }
            }
        }
        if !failed.is_empty() {
            failed.sort();
            return Ok((Checks::Failed, failed));
        }
        if running {
            return Ok((Checks::Running, Vec::new()));
        }
        Ok((
            if count > 0 {
                Checks::Passed
            } else {
                Checks::None
            },
            Vec::new(),
        ))
    }

    /// POST repos/{repo}/pulls/{number}/copilot-code-review with {"review_effort": effort}, or an empty object if
    /// effort is None. Status 409 means that a review is already on its way, which is fine.
    pub async fn request_copilot(
        &self,
        repo: &str,
        number: i64,
        effort: Option<&str>,
    ) -> Result<(), GitHubError> {
        let payload = match effort {
            None => json!({}),
            Some(effort) => json!({"review_effort": effort}),
        };
        match self
            .call(
                "POST",
                &format!("repos/{repo}/pulls/{number}/copilot-code-review"),
                Some(payload),
                false,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.status == Some(409) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Copilot's latest review with its comments, or None if there is none yet. A refusal only counts if there is
    /// nothing else.
    ///
    /// GET repos/{repo}/pulls/{number}/reviews, all pages, oldest first: those with `is_copilot_code_review` true and
    /// a state other than "PENDING". Then GET repos/{repo}/pulls/{number}/comments, all pages: those whose
    /// `pull_request_review_id` is this review. (The list below reviews/{id} has no line numbers.) `line` may be
    /// missing or null, then `original_line` counts. `severity` is `copilot_code_review_severity`.
    pub async fn copilot_review(
        &self,
        repo: &str,
        number: i64,
    ) -> Result<Option<Review>, GitHubError> {
        let reviews = self
            .call(
                "GET",
                &format!("repos/{repo}/pulls/{number}/reviews"),
                None,
                true,
            )
            .await?;
        let reviews = items(&reviews);
        let copilot: Vec<&Value> = reviews
            .iter()
            .filter(|review| {
                review.get("is_copilot_code_review").is_some_and(is_truthy)
                    && review.get("state").and_then(Value::as_str) != Some("PENDING")
            })
            .collect();
        if copilot.is_empty() {
            return Ok(None);
        }
        let latest = copilot
            .iter()
            .rev()
            .copied()
            .find(|review| !refused(review))
            .unwrap_or(*copilot.last().expect("nonempty"));
        let raw = self
            .call(
                "GET",
                &format!("repos/{repo}/pulls/{number}/comments"),
                None,
                true,
            )
            .await?;
        let latest_id = latest.get("id").ok_or_else(|| missing("id"))?;
        let mut comments = Vec::new();
        for comment in items(&raw) {
            if !json_equal(comment.get("pull_request_review_id"), Some(latest_id)) {
                continue;
            }
            let line = match comment.get("line") {
                Some(value) if !value.is_null() => optional_i64(Some(value))?,
                _ => optional_i64(comment.get("original_line"))?,
            };
            let severity = comment
                .get("copilot_code_review_severity")
                .filter(|value| !value.is_null())
                .and_then(Value::as_str)
                .map(str::to_string);
            comments.push(Comment {
                id: required_i64(comment, "id")?,
                url: required_str(comment, "html_url")?.to_string(),
                path: required_str(comment, "path")?.to_string(),
                line,
                body: required_str(comment, "body")?.to_string(),
                severity,
            });
        }
        Ok(Some(Review {
            refused: refused(latest),
            body: words(latest.get("body").and_then(Value::as_str)),
            comments,
        }))
    }

    /// The logins of people whose last word is "CHANGES_REQUESTED", sorted. Of each person only the latest review
    /// with state APPROVED, CHANGES_REQUESTED or DISMISSED counts. Copilot's reviews are ignored.
    pub async fn objections(&self, repo: &str, number: i64) -> Result<Vec<String>, GitHubError> {
        let reviews = self
            .call(
                "GET",
                &format!("repos/{repo}/pulls/{number}/reviews"),
                None,
                true,
            )
            .await?;
        let mut latest: BTreeMap<String, String> = BTreeMap::new();
        for review in items(&reviews) {
            if review.get("is_copilot_code_review").is_some_and(is_truthy) {
                continue;
            }
            let state = required_str(review, "state")?;
            if !matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
                continue;
            }
            let person = review
                .get("user")
                .and_then(Value::as_object)
                .and_then(|user| user.get("login"))
                .and_then(Value::as_str)
                .unwrap_or("a deleted account")
                .to_string();
            latest.insert(person, state.to_string());
        }
        Ok(latest
            .into_iter()
            .filter(|(_, state)| state == "CHANGES_REQUESTED")
            .map(|(login, _)| login)
            .collect())
    }

    /// Whether a comment contains this text. GET repos/{repo}/issues/{number}/comments, all pages.
    pub async fn commented(
        &self,
        repo: &str,
        number: i64,
        mark: &str,
    ) -> Result<bool, GitHubError> {
        let found = self
            .call(
                "GET",
                &format!("repos/{repo}/issues/{number}/comments"),
                None,
                true,
            )
            .await?;
        Ok(items(&found).iter().any(|comment| {
            comment
                .get("body")
                .and_then(Value::as_str)
                .is_some_and(|body| body.contains(mark))
        }))
    }

    /// POST repos/{repo}/issues/{number}/comments
    pub async fn comment(&self, repo: &str, number: i64, text: &str) -> Result<(), GitHubError> {
        self.call(
            "POST",
            &format!("repos/{repo}/issues/{number}/comments"),
            Some(json!({"body": text})),
            false,
        )
        .await?;
        Ok(())
    }

    /// PUT repos/{repo}/pulls/{number}/merge with merge_method "merge", `sha` so that nothing newer than `head` is
    /// merged, and `commit_message`. The title stays GitHub's own.
    pub async fn merge(
        &self,
        repo: &str,
        number: i64,
        head: &str,
        message: &str,
    ) -> Result<(), GitHubError> {
        self.call(
            "PUT",
            &format!("repos/{repo}/pulls/{number}/merge"),
            Some(json!({
                "merge_method": "merge",
                "sha": head,
                "commit_message": message,
            })),
            false,
        )
        .await?;
        Ok(())
    }
}

fn query_encode(text: &str) -> String {
    compat::percent_encode(text, "").replace("%20", "+")
}

fn json_equal(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            if left == right {
                return true;
            }
            match (left.as_f64(), right.as_f64()) {
                (Some(left), Some(right)) => left == right,
                _ => false,
            }
        }
        (None, None) => true,
        _ => false,
    }
}
