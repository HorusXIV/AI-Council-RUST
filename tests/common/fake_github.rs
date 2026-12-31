//! GitHub as a folder and an object that remembers what it was asked, for the tests of pull requests.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::rc::Rc;
use std::env;
use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use ai_council::github::{Checks, GitHubError, PullRequest, Review};
use serde_json::json;
use tempfile::TempDir;

use crate::common::base;
use ai_council::orchestrator::pull_requests::GitHubApi;
use ai_council::models::TaskKind;
use crate::common::fake_office::{behave, start, write, Answer, Behave, FakeTurn, StartOptions, TestOffice, TestSettings};

#[allow(unused_imports)]
pub use ai_council::models::PullState as P;

pub const REPO: &str = "lea/shop";
pub const APPROVE: &str = r#"{"verdict": "approve"}"#;

/// Runs git in a folder and returns its trimmed output.
pub fn git(args: &[&str], cwd: &Path) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The global git configuration used by the fake GitHub. The ssh command finds the bare repository
/// in the local configuration (`council.fakeGithub`) of the repository from which git is called.
pub fn ensure_config() -> PathBuf {
    static CONFIG: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    let folder = CONFIG.get_or_init(|| {
        let folder = tempfile::tempdir().expect("fake GitHub configuration folder");
        let ssh = folder.path().join("ssh");
        fs::write(
            &ssh,
            "#!/bin/sh\n\
             folder=$(git config --get council.fakeGithub)\n\
             if [ -z \"$folder\" ]; then\n\
               echo \"fake GitHub: council.fakeGithub is not set\" >&2\n\
               exit 1\n\
             fi\n\
             program=${2%% *}\n\
             exec \"$program\" \"$folder\"\n",
        )
        .expect("write fake ssh");
        let mut permissions = fs::metadata(&ssh).expect("ssh metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&ssh, permissions).expect("make ssh executable");
        let config = folder.path().join("gitconfig");
        fs::write(
            &config,
            format!(
                "[user]\n\tname = Lea\n\temail = lea@example.org\n\
                 [core]\n\tsshCommand = {}\n\
                 [ssh]\n\tvariant = simple\n",
                ssh.display()
            ),
        )
        .expect("write fake gitconfig");
        // SAFETY: set once before any test using the fake GitHub starts git.
        unsafe {
            env::set_var("GIT_CONFIG_GLOBAL", &config);
        }
        folder
    });
    let path = folder.path().join("gitconfig");
    path
}

/// The repository on GitHub, which is a folder here, and `source` as a clone of it.
pub fn shared(tmp: &Path, source: &Path) -> PathBuf {
    ensure_config();
    let folder = tmp.join("github");
    base::git(
        tmp,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            folder.to_str().expect("github folder path"),
        ],
    );
    base::git(
        source,
        &[
            "config",
            "council.fakeGithub",
            folder.to_str().expect("github folder path"),
        ],
    );
    base::git(
        source,
        &["remote", "add", "origin", &format!("git@github.com:{REPO}.git")],
    );
    base::git(source, &["push", "-q", "origin", "main"]);
    folder
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakePull {
    pub branch: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub open: bool,
    pub merged: bool,
    pub sha: Option<String>,
    pub own: Option<bool>,
    pub message: Option<String>,
}

/// What GitHub remembers. The methods are those of `ai_council.github.GitHub`.
pub struct Hub {
    pub folder: PathBuf,
    pub said: RefCell<Vec<String>>,
    pub asked: RefCell<Vec<String>>,
    pub trouble: RefCell<HashMap<String, Vec<GitHubError>>>,
    pub pull: RefCell<Option<FakePull>>,
    pub review: RefCell<Option<Review>>,
    pub people: RefCell<Vec<String>>,
    pub state: RefCell<(Checks, Vec<String>)>,
    pub mergeable: RefCell<Option<bool>>,
    pub answer: RefCell<Option<Review>>,
    pub effort: RefCell<Option<String>>,
    pub files: RefCell<Vec<String>>,
    pub authors: RefCell<BTreeSet<String>>,
    pub before: RefCell<HashMap<String, Rc<dyn Fn(&Hub)>>>,
    pub after: RefCell<HashMap<String, Rc<dyn Fn(&Hub)>>>,
    pub after_look: RefCell<Option<Rc<dyn Fn(PullRequest) -> PullRequest>>>,
    pub request_copilot_override: RefCell<Option<Rc<dyn Fn(&Hub) -> Result<(), GitHubError>>>>,
}

impl Hub {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
            said: RefCell::new(Vec::new()),
            asked: RefCell::new(Vec::new()),
            trouble: RefCell::new(HashMap::new()),
            pull: RefCell::new(None),
            review: RefCell::new(None),
            people: RefCell::new(Vec::new()),
            state: RefCell::new((Checks::Passed, Vec::new())),
            mergeable: RefCell::new(Some(true)),
            answer: RefCell::new(None),
            effort: RefCell::new(None),
            files: RefCell::new(Vec::new()),
            authors: RefCell::new(BTreeSet::new()),
            before: RefCell::new(HashMap::new()),
            after: RefCell::new(HashMap::new()),
            after_look: RefCell::new(None),
            request_copilot_override: RefCell::new(None),
        }
    }

    pub fn on_before(&self, name: &str, hook: Rc<dyn Fn(&Hub)>) {
        self.before.borrow_mut().insert(name.to_string(), hook);
    }

    pub fn on_after(&self, name: &str, hook: Rc<dyn Fn(&Hub)>) {
        self.after.borrow_mut().insert(name.to_string(), hook);
    }

    pub fn set_after_look(&self, hook: Option<Rc<dyn Fn(PullRequest) -> PullRequest>>) {
        *self.after_look.borrow_mut() = hook;
    }

    pub fn set_request_copilot_override(&self, hook: Option<Rc<dyn Fn(&Hub) -> Result<(), GitHubError>>>) {
        *self.request_copilot_override.borrow_mut() = hook;
    }

    fn call_before(&self, name: &str) {
        let hook = self.before.borrow().get(name).cloned();
        if let Some(hook) = hook {
            hook(self);
        }
    }

    fn call_after(&self, name: &str) {
        let hook = self.after.borrow().get(name).cloned();
        if let Some(hook) = hook {
            hook(self);
        }
    }

    pub fn tip(&self, branch: &str) -> String {
        git(
            &[
                "for-each-ref",
                "--format=%(objectname)",
                &format!("refs/heads/{branch}"),
            ],
            &self.folder,
        )
    }

    fn record(&self, name: &str) -> Result<(), GitHubError> {
        self.asked.borrow_mut().push(name.to_string());
        let mut trouble = self.trouble.borrow_mut();
        if let Some(errors) = trouble.get_mut(name) {
            if !errors.is_empty() {
                let error = errors.remove(0);
                if errors.is_empty() {
                    trouble.remove(name);
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn fail(&self, name: &str, error: GitHubError) {
        self.trouble
            .borrow_mut()
            .entry(name.to_string())
            .or_default()
            .push(error);
    }

    pub fn fail_many(&self, name: &str, errors: impl IntoIterator<Item = GitHubError>) {
        self.trouble
            .borrow_mut()
            .entry(name.to_string())
            .or_default()
            .extend(errors);
    }

    pub fn set_answer(&self, review: Option<Review>) {
        *self.answer.borrow_mut() = review;
    }

    pub fn set_people(&self, people: Vec<String>) {
        *self.people.borrow_mut() = people;
    }

    pub fn set_checks(&self, state: (Checks, Vec<String>)) {
        *self.state.borrow_mut() = state;
    }

    pub fn set_mergeable(&self, mergeable: Option<bool>) {
        *self.mergeable.borrow_mut() = mergeable;
    }

    pub fn said(&self) -> Vec<String> {
        self.said.borrow().clone()
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.borrow().clone()
    }

    pub fn pull(&self) -> Option<FakePull> {
        self.pull.borrow().clone()
    }

    pub fn set_pull(&self, pull: Option<FakePull>) {
        *self.pull.borrow_mut() = pull;
    }

    pub fn update_pull(&self, change: impl FnOnce(&mut FakePull)) {
        if let Some(pull) = self.pull.borrow_mut().as_mut() {
            change(pull);
        }
    }

    pub fn set_trouble(&self, name: &str, errors: Vec<GitHubError>) {
        self.trouble.borrow_mut().insert(name.to_string(), errors);
    }

    pub fn set_review(&self, review: Option<Review>) {
        *self.review.borrow_mut() = review;
    }

    fn look_inner(&self, number: i64) -> PullRequest {
        let pull = self.pull.borrow();
        let p = pull.as_ref().expect("no pull request");
        let head = p
            .sha
            .as_deref()
            .filter(|sha| !sha.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.tip(&p.branch));
        PullRequest {
            number,
            url: "https://github.com/lea/shop/pull/1".to_string(),
            open: p.open,
            merged: p.merged,
            head,
            branch: p.branch.clone(),
            base: p.base.clone(),
            own: p.own.unwrap_or(true),
            mergeable: *self.mergeable.borrow(),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl GitHubApi for Hub {
    async fn find(&self, repo: &str, branch: &str) -> Result<Option<PullRequest>, GitHubError> {
        self.call_before("find");
        self.record("find")?;
        assert_eq!(repo, REPO);
        let matches = self
            .pull
            .borrow()
            .as_ref()
            .is_some_and(|pull| pull.branch == branch);
        if matches {
            let mut found = self.look_inner(1);
            if let Some(transform) = self.after_look.borrow().clone() {
                found = transform(found);
            }
            self.call_after("find");
            Ok(Some(found))
        } else {
            self.call_after("find");
            Ok(None)
        }
    }

    async fn open(
        &self,
        repo: &str,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, GitHubError> {
        self.call_before("open");
        self.record("open")?;
        assert_eq!(repo, REPO);
        assert!(!self.tip(branch).is_empty());
        {
            let pull = self.pull.borrow();
            assert!(
                pull.as_ref()
                    .map_or(true, |pull| pull.sha.as_deref() == Some("old")),
                "a second pull request"
            );
        }
        *self.pull.borrow_mut() = Some(FakePull {
            branch: branch.to_string(),
            base: base.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            open: true,
            merged: false,
            ..Default::default()
        });
        let found = self.look_inner(1);
        self.call_after("open");
        Ok(found)
    }

    async fn look(&self, repo: &str, number: i64) -> Result<PullRequest, GitHubError> {
        self.call_before("look");
        self.record("look")?;
        assert_eq!(repo, REPO);
        let mut found = self.look_inner(number);
        if let Some(transform) = self.after_look.borrow().clone() {
            found = transform(found);
        }
        self.call_after("look");
        Ok(found)
    }

    async fn request_copilot(
        &self,
        repo: &str,
        _number: i64,
        effort: Option<&str>,
    ) -> Result<(), GitHubError> {
        self.call_before("request_copilot");
        self.record("request_copilot")?;
        assert_eq!(repo, REPO);
        if let Some(hook) = self.request_copilot_override.borrow().clone() {
            return hook(self);
        }
        *self.effort.borrow_mut() = effort.map(str::to_string);
        *self.review.borrow_mut() = self.answer.borrow().clone();
        self.call_after("request_copilot");
        Ok(())
    }

    async fn copilot_review(
        &self,
        repo: &str,
        _number: i64,
    ) -> Result<Option<Review>, GitHubError> {
        self.call_before("copilot_review");
        self.record("copilot_review")?;
        assert_eq!(repo, REPO);
        let found = self.review.borrow().clone();
        self.call_after("copilot_review");
        Ok(found)
    }

    async fn objections(&self, repo: &str, _number: i64) -> Result<Vec<String>, GitHubError> {
        assert_eq!(repo, REPO);
        Ok(self.people.borrow().clone())
    }

    async fn checks(
        &self,
        repo: &str,
        commit: &str,
    ) -> Result<(Checks, Vec<String>), GitHubError> {
        self.call_before("checks");
        assert_eq!(repo, REPO);
        let branch = self
            .pull
            .borrow()
            .as_ref()
            .expect("no pull request")
            .branch
            .clone();
        assert_eq!(commit, self.tip(&branch));
        let found = self.state.borrow().clone();
        self.call_after("checks");
        Ok(found)
    }

    async fn comment(&self, repo: &str, _number: i64, text: &str) -> Result<(), GitHubError> {
        self.call_before("comment");
        self.record("comment")?;
        assert_eq!(repo, REPO);
        self.said.borrow_mut().push(text.to_string());
        self.call_after("comment");
        Ok(())
    }

    async fn merge(
        &self,
        repo: &str,
        _number: i64,
        head: &str,
        message: &str,
    ) -> Result<(), GitHubError> {
        self.call_before("merge");
        self.record("merge")?;
        assert_eq!(repo, REPO);
        let branch = self
            .pull
            .borrow()
            .as_ref()
            .expect("no pull request")
            .branch
            .clone();
        assert_eq!(head, self.tip(&branch));
        *self.files.borrow_mut() = git(
            &["ls-tree", "-r", "--name-only", head],
            &self.folder,
        )
        .lines()
        .map(str::to_string)
        .collect();
        *self.authors.borrow_mut() = git(&["log", "--format=%an", head], &self.folder)
            .lines()
            .map(str::to_string)
            .collect();
        let mut pull = self.pull.borrow_mut();
        let p = pull.as_mut().expect("no pull request");
        p.open = false;
        p.merged = true;
        p.message = Some(message.to_string());
        p.sha = Some(head.to_string());
        drop(pull);
        self.call_after("merge");
        Ok(())
    }

    async fn contains(
        &self,
        repo: &str,
        branch: &str,
        commit: &str,
    ) -> Result<bool, GitHubError> {
        assert_eq!(repo, REPO);
        let output = Command::new("git")
            .args(["merge-base", "--is-ancestor", commit, branch])
            .current_dir(&self.folder)
            .output()
            .expect("run git");
        Ok(output.status.success())
    }

    async fn commented(
        &self,
        repo: &str,
        _number: i64,
        mark: &str,
    ) -> Result<bool, GitHubError> {
        assert_eq!(repo, REPO);
        Ok(self
            .said
            .borrow()
            .iter()
            .any(|text| text.contains(mark)))
    }
}

/// A judgement as the senior agent writes it.
pub fn decision(
    decision: &str,
    reason: &str,
    comments: &[(i64, bool, &str)],
    fixes: &[&str],
) -> String {
    let fixes: Vec<_> = fixes
        .iter()
        .map(|title| json!({"title": title, "instructions": format!("do {title}")}))
        .collect();
    let comments: Vec<_> = comments
        .iter()
        .map(|(id, valid, reason)| {
            json!({"id": id, "valid": valid, "reason": reason})
        })
        .collect();
    json!({
        "decision": decision,
        "reason": reason,
        "comments": comments,
        "fixes": fixes,
    })
    .to_string()
}

/// The usual approval, with no comments or fixes.
pub fn approve(reason: &str) -> String {
    decision("merge", reason, &[], &[])
}

/// A helper for code that wants an immediately ready future.
pub fn ready<T>(value: T) -> impl Future<Output = T> {
    async move { value }
}

/// The kind of office the pull request tests use, with a scripted senior and fake GitHub.
pub struct OfficeSpec {
    pub judgments: Vec<String>,
    pub behave: Option<Behave>,
    pub copilot: bool,
    pub tasks: Vec<(String, serde_json::Value)>,
}

impl OfficeSpec {
    pub fn new(judgments: Vec<String>) -> Self {
        Self {
            judgments,
            behave: None,
            copilot: false,
            tasks: Vec::new(),
        }
    }
    pub fn copilot(mut self, copilot: bool) -> Self { self.copilot = copilot; self }
    pub fn behave(mut self, behave: Behave) -> Self { self.behave = Some(behave); self }
    pub fn task(mut self, key: impl Into<String>, value: serde_json::Value) -> Self {
        self.tasks.push((key.into(), value));
        self
    }
}

pub async fn office(
    settings: &mut TestSettings,
    source: &Path,
    shared: &Path,
    spec: OfficeSpec,
) -> Rc<TestOffice> {
    settings.github.look_every = 0.05;
    settings.github.checks_appear_within = 0.2;
    let hub = Rc::new(Hub::new(shared));
    let left = Rc::new(RefCell::new(VecDeque::from(spec.judgments)));
    let custom = spec.behave;
    let script = behave(move |turn, office| {
        let left = Rc::clone(&left);
        let custom = custom.clone();
        async move {
            match turn.task.contract.kind {
                TaskKind::Review => return Ok(Answer::from(APPROVE)),
                TaskKind::Judge => {
                    let text = left
                        .borrow_mut()
                        .pop_front()
                        .expect("no judgement left for the senior agent");
                    return Ok(Answer::from(text));
                }
                _ => {}
            }
            if let Some(custom) = custom {
                return custom(turn, office).await;
            }
            let first = turn
                .task
                .contract
                .objective
                .split_whitespace()
                .next()
                .unwrap_or("work")
                .to_lowercase();
            write(&turn, &format!("{first}.py"), "x\n");
            Ok(Answer::from(""))
        }
    });
    let mut options = StartOptions::new()
        .github(true)
        .copilot(spec.copilot)
        .hub(Rc::clone(&hub));
    if spec.tasks.is_empty() {
        options = options.task(
            "a",
            json!({"objective": "Add codes", "risk": "medium"}),
        );
    } else {
        for (key, value) in spec.tasks {
            options = options.task(key, value);
        }
    }
    let found = start(settings, source, script, options).await;
    let origin = ai_council::remote::origin(source)
        .await
        .expect("origin of source");
    found.pulls.add(&found.job.id, origin).expect("add pull");
    found
}

pub fn judged(office: &TestOffice) -> Vec<FakeTurn> {
    let mut found: Vec<_> = office
        .fakes
        .values()
        .flat_map(|fake| {
            fake.turns()
                .iter()
                .filter(|turn| turn.task.contract.kind == TaskKind::Judge)
                .cloned()
                .collect::<Vec<_>>()
        })
        .collect();
    found.sort_by(|a, b| {
        a.task
            .created_at
            .partial_cmp(&b.task.created_at)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    found
}
