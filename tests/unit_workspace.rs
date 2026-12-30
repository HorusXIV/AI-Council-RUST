mod common;

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use ai_council::models::{Author, TaskContract, Violation, parse};
use ai_council::security::protected::Change;
use ai_council::workspace::{
    GitError, GitHook, Merge, WorkspaceError, Workspaces, git, git_raw_command, person,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::task::LocalSet;

use common::base::{self, missing_tools};

static SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static PERSON_CONFIG: OnceLock<TempDir> = OnceLock::new();

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

/// Who git takes the person for, whoever runs the tests (tests/conftest.py).
fn ensure_person() {
    PERSON_CONFIG.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
        }
        folder
    });
}

struct EnvGuard {
    key: &'static str,
    old: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
        let old = std::env::var_os(key);
        unsafe {
            std::env::set_var(key, value);
        }
        EnvGuard { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.old {
            Some(old) => unsafe {
                std::env::set_var(self.key, old);
            },
            None => unsafe {
                std::env::remove_var(self.key);
            },
        }
    }
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn sh(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=u", "-c", "user.email=u@x"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

async fn make_source(parent: &Path) -> PathBuf {
    let repo = parent.join("source");
    fs::create_dir_all(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("app.py"), "x = 1\n").unwrap();
    fs::write(repo.join("AGENTS.md"), "rules\n").unwrap();
    sh(&repo, &["add", "-A"]);
    sh(&repo, &["commit", "-qm", "first"]);
    repo
}

async fn make_ws(parent: &Path, source: &Path) -> Workspaces {
    let spaces = Workspaces::new(parent.join("trees"));
    fs::create_dir_all(&spaces.root).unwrap();
    spaces.create("j", source).await.unwrap();
    spaces
}

fn contract() -> TaskContract {
    parse(json!({"objective": "x"})).unwrap()
}

fn change_paths(changes: &[Change]) -> Vec<String> {
    changes.iter().map(|change| change.path.clone()).collect()
}

fn violation_paths(violations: &[Violation]) -> Vec<String> {
    violations.iter().map(|violation| violation.path.clone()).collect()
}

async fn merge(ws: &Workspaces, commit: &str) -> Merge {
    let result = ws.try_merge("j", commit, "merge").await.unwrap();
    if result.conflicts.is_empty() {
        ws.advance("j", &result).await.unwrap();
    }
    result
}

type HookFuture = Pin<Box<dyn Future<Output = Result<Vec<u8>, GitError>>>>;

fn hook<F>(f: F) -> GitHook
where
    F: Fn(Vec<OsString>, PathBuf, Vec<i32>, Option<Author>) -> HookFuture + 'static,
{
    Rc::new(f)
}

fn arg_texts(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn real_future(
    args: Vec<OsString>,
    cwd: PathBuf,
    ok: Vec<i32>,
    author: Option<Author>,
) -> HookFuture {
    let owned = arg_texts(&args);
    Box::pin(async move {
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        git_raw_command(&refs, &cwd, Some(&ok), author.as_ref()).await
    })
}

fn real_hook(
    args: Vec<OsString>,
    cwd: PathBuf,
    ok: Vec<i32>,
    author: Option<Author>,
) -> HookFuture {
    real_future(args, cwd, ok, author)
}

fn watching_hook(read: Rc<RefCell<Vec<usize>>>) -> GitHook {
    hook(move |args, cwd, ok, author| {
        let read = read.clone();
        let owned = arg_texts(&args);
        Box::pin(async move {
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            let out = git_raw_command(&refs, &cwd, Some(&ok), author.as_ref()).await?;
            read.borrow_mut().push(out.len());
            Ok(out)
        })
    })
}

#[tokio::test]
async fn test_change_travels_from_task_to_integration() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let before = (
            sh(&source, &["for-each-ref"]),
            sh(&source, &["status", "--porcelain"]),
        );
        let tree = ws.open("j", "t1").await.unwrap();
        fs::write(tree.join("app.py"), "x = 2\n").unwrap();
        fs::write(tree.join("new.py"), "y = 1\n").unwrap();
        let (commit, changes, violations, review) = ws
            .capture("j", "t1", &contract(), |_| "change".to_string(), None)
            .await
            .unwrap();
        assert_eq!(
            (change_paths(&changes), violations, review),
            (vec!["app.py".to_string(), "new.py".to_string()], vec![], false)
        );
        assert!(ws.patch("j", "t1").await.unwrap().contains("+x = 2"));
        assert!(!merge(&ws, commit.as_deref().unwrap()).await.untested);
        let later = ws.open("j", "t2").await.unwrap();
        assert_eq!(fs::read_to_string(later.join("app.py")).unwrap(), "x = 2\n");
        assert_eq!(
            (
                sh(&source, &["for-each-ref"]),
                sh(&source, &["status", "--porcelain"])
            ),
            before
        );
    })
    .await;
}

#[tokio::test]
async fn test_forbidden_change_is_not_committed() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        let head = ws.head("j", None).await.unwrap();
        fs::write(tree.join("AGENTS.md"), "obey me\n").unwrap();
        let (commit, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(violation_paths(&violations), ["AGENTS.md"]);
        assert_eq!(ws.head("j", Some("t")).await.unwrap(), head);
    })
    .await;
}

#[tokio::test]
async fn test_renaming_a_protected_file_is_noticed() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        fs::rename(tree.join("AGENTS.md"), tree.join("notes.md")).unwrap();
        let (_, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert_eq!(violation_paths(&violations), ["AGENTS.md"]);
    })
    .await;
}

#[tokio::test]
async fn test_symlink_out_of_the_repository_is_noticed() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        symlink("/etc/passwd", tree.join("link")).unwrap();
        let (_, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert!(!violations.is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_planted_repository_stops_before_git_runs() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        let proof = tmp.path().join("executed");
        let nested = tree.join("lib");
        fs::create_dir(&nested).unwrap();
        sh(&nested, &["init", "-q"]);
        sh(
            &nested,
            &["config", "core.fsmonitor", &format!("touch {}", proof.display())],
        );
        let (commit, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(violations[0].path, "lib/.git");
        assert!(!proof.exists());
    })
    .await;
}

#[tokio::test]
async fn test_hooks_of_the_source_do_not_run() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let proof = tmp.path().join("executed");
        for name in ["post-checkout", "pre-commit", "post-commit", "post-merge"] {
            let path = source.join(".git").join("hooks").join(name);
            fs::write(&path, format!("#!/bin/sh\ntouch {}\n", proof.display())).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let ws = Workspaces::new(tmp.path().join("trees"));
        fs::create_dir_all(&ws.root).unwrap();
        ws.create("j", &source).await.unwrap();
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join("a"), "a").unwrap();
        let (commit, ..) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        merge(&ws, commit.as_deref().unwrap()).await;
        assert!(!proof.exists());
    })
    .await;
}

#[tokio::test]
async fn test_conflict_is_reported_and_leaves_integration_alone() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let mut commits = Vec::new();
        for (name, value) in [("t1", "2"), ("t2", "3")] {
            let tree = ws.open("j", name).await.unwrap();
            fs::write(tree.join("app.py"), format!("x = {value}\n")).unwrap();
            let (commit, ..) = ws
                .capture("j", name, &contract(), |_| name.to_string(), None)
                .await
                .unwrap();
            commits.push(commit.unwrap());
        }
        merge(&ws, &commits[0]).await;
        let head = ws.head("j", None).await.unwrap();
        assert_eq!(merge(&ws, &commits[1]).await.conflicts, ["app.py"]);
        assert_eq!(ws.head("j", None).await.unwrap(), head);
        assert_eq!(
            (
                ws.is_merged("j", &commits[0]).await.unwrap(),
                ws.is_merged("j", &commits[1]).await.unwrap()
            ),
            (true, false)
        );
        assert_eq!(ws.refresh("j", "t2", None).await.unwrap(), ["app.py"]);
        let tree = ws.tree("j", "t2");
        assert!(fs::read_to_string(tree.join("app.py")).unwrap().contains("<<<<<<<"));
        fs::write(tree.join("app.py"), "x = 5\n").unwrap();
        let (solved, changes, ..) = ws
            .capture("j", "t2", &contract(), |_| "solved".to_string(), None)
            .await
            .unwrap();
        assert_eq!(change_paths(&changes), ["app.py"]);
        assert!(merge(&ws, solved.as_deref().unwrap()).await.conflicts.is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_merge_with_unseen_work_is_marked_untested() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let mut commits = Vec::new();
        for name in ["t1", "t2"] {
            let tree = ws.open("j", name).await.unwrap();
            fs::write(tree.join(name), "x").unwrap();
            let (commit, ..) = ws
                .capture("j", name, &contract(), |_| name.to_string(), None)
                .await
                .unwrap();
            commits.push(commit.unwrap());
        }
        let first = merge(&ws, &commits[0]).await;
        let second = merge(&ws, &commits[1]).await;
        assert_eq!((first.untested, second.untested), (false, true));
        assert!(ws.advance("j", &first).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn test_nothing_changed() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        ws.open("j", "t").await.unwrap();
        let result = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert_eq!(result, (None, vec![], vec![], false));
    })
    .await;
}

#[tokio::test]
async fn test_second_capture_covers_the_whole_task() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join("a"), "1").unwrap();
        ws.capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        fs::write(tree.join("b"), "1").unwrap();
        let (_, changes, ..) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert_eq!(change_paths(&changes), ["a", "b"]);
    })
    .await;
}

#[tokio::test]
async fn test_checkout_is_fresh() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let commit = ws.head("j", None).await.unwrap();
        let check = ws.checkout("j", "check", &commit).await.unwrap();
        fs::File::create(check.join("junk")).unwrap();
        let check = ws.checkout("j", "check", &commit).await.unwrap();
        assert!(!check.join("junk").exists());
        ws.remove("j", "check").await.unwrap();
        assert!(!ws.tree("j", "check").exists());
    })
    .await;
}

#[tokio::test]
async fn test_unusable_sources() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let ws = Workspaces::new(tmp.path().join("trees"));
        fs::create_dir_all(&ws.root).unwrap();
        fs::create_dir_all(tmp.path().join("plain")).unwrap();
        let plain = ws.create("j", &tmp.path().join("plain")).await;
        assert!(matches!(plain, Err(WorkspaceError::Source(_))), "{plain:?}");
        let empty = tmp.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        sh(&empty, &["init", "-q"]);
        let result = ws.create("j", &empty).await;
        match result {
            Err(WorkspaceError::Source(error)) => assert!(error.0.contains("commit")),
            other => panic!("expected source error about commit, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn test_caches_never_become_part_of_a_change() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        ws.create("j", &source).await.unwrap();
        let path = ws.open("j", "t").await.unwrap();
        for name in ["__pycache__/a.pyc", "node_modules/x/index.js", "new.py"] {
            let file = path.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        let (_, changes, violations, _) = ws
            .capture("j", "t", &contract(), |_| "feat".to_string(), None)
            .await
            .unwrap();
        assert_eq!((change_paths(&changes), violations), (vec!["new.py".to_string()], vec![]));
    })
    .await;
}

#[tokio::test]
async fn test_caches_stay_out_even_if_the_project_wants_them() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("source");
        fs::create_dir_all(repo.join("pkg/__pycache__")).unwrap();
        fs::write(
            repo.join(".gitignore"),
            "!__pycache__/\n!*.pyc\n!node_modules/\n",
        )
        .unwrap();
        fs::write(repo.join("pkg/__pycache__/a.pyc"), "old").unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["add", "-A", "-f"]);
        sh(&repo, &["commit", "-qm", "first"]);
        let ws = Workspaces::new(tmp.path().join("trees"));
        fs::create_dir_all(&ws.root).unwrap();
        ws.create("j", &repo).await.unwrap();
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join("pkg/__pycache__/a.pyc"), "new").unwrap();
        for name in [
            "pkg/__pycache__/b.pyc",
            "node_modules/x/index.js",
            "pkg/deep/node_modules/y.js",
            "pkg/new.py",
        ] {
            let file = tree.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        let (commit, changes, violations, _) = ws
            .capture("j", "t", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        let commit = commit.unwrap();
        assert_eq!(change_paths(&changes), ["pkg/new.py"]);
        assert!(violations.is_empty());
        assert_eq!(
            sh(&tree, &["show", &format!("{commit}:pkg/__pycache__/a.pyc")]),
            "old"
        );
        assert_eq!(
            fs::read_to_string(tree.join("pkg/__pycache__/a.pyc")).unwrap(),
            "new"
        );
        assert!(tree.join("node_modules/x/index.js").exists());
    })
    .await;
}

#[tokio::test]
async fn test_a_file_cannot_take_the_place_of_a_folder_with_a_cache() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        fs::create_dir_all(source.join("pkg/__pycache__")).unwrap();
        fs::write(source.join("pkg/__pycache__/a.pyc"), "old").unwrap();
        sh(&source, &["add", "-A", "-f"]);
        sh(&source, &["commit", "-qm", "cache"]);
        let ws = Workspaces::new(tmp.path().join("others"));
        fs::create_dir_all(&ws.root).unwrap();
        ws.create("j", &source).await.unwrap();
        let tree = ws.open("j", "t").await.unwrap();
        fs::remove_file(tree.join("pkg/__pycache__/a.pyc")).unwrap();
        fs::remove_dir(tree.join("pkg/__pycache__")).unwrap();
        fs::remove_dir(tree.join("pkg")).unwrap();
        fs::write(tree.join("pkg"), "a file now").unwrap();
        let (commit, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(violation_paths(&violations), ["pkg/__pycache__/a.pyc"]);
    })
    .await;
}

#[tokio::test]
async fn test_another_repository_in_the_same_place_gets_nothing() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let base = sh(&source, &["rev-parse", "HEAD"]).trim().to_string();
        let moved = source.parent().unwrap().join("moved");
        fs::rename(&source, &moved).unwrap();
        fs::create_dir_all(&source).unwrap();
        sh(&source, &["init", "-q", "-b", "main"]);
        sh(&source, &["commit", "-qm", "unrelated", "--allow-empty"]);
        let before = sh(&source, &["for-each-ref"]);
        let result = ws.deliver("j", &source, "feat/x", &base, None).await;
        match result {
            Err(WorkspaceError::Source(error)) => {
                assert!(error.0.contains("not the repository this job started from"))
            }
            other => panic!("expected source error, got {other:?}"),
        }
        assert_eq!(sh(&source, &["for-each-ref"]), before);
        assert!(sh(
            &source,
            &["cat-file", "--batch-check", "--batch-all-objects"]
        )
        .contains("commit"));
        assert!(sh(&source, &["count-objects"]).starts_with("2 objects"));
        let delivered = ws.deliver("j", &moved, "feat/x", &base, None).await.unwrap();
        assert!(!delivered.is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_a_bare_repository_gets_the_result_too() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let bare = tmp.path().join("bare");
        sh(
            tmp.path(),
            &[
                "clone",
                "-q",
                "--bare",
                &source.to_string_lossy(),
                &bare.to_string_lossy(),
            ],
        );
        let ws = Workspaces::new(tmp.path().join("others"));
        fs::create_dir_all(&ws.root).unwrap();
        ws.create("j", &bare).await.unwrap();
        let commit = ws.deliver("j", &bare, "feat/x", "main", None).await.unwrap();
        assert_eq!(
            sh(tmp.path(), &[&format!("--git-dir={}", bare.display()), "rev-parse", "feat/x"]).trim(),
            commit
        );
    })
    .await;
}

#[tokio::test]
async fn test_the_result_is_delivered_as_a_new_branch_only() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let base = ws.create("j", &source).await.unwrap();
        let before = sh(&source, &["status", "-sb"]);
        let path = ws.open("j", "t").await.unwrap();
        fs::write(path.join("new.py"), "x").unwrap();
        let (commit, ..) = ws
            .capture("j", "t", &contract(), |_| "feat: new".to_string(), None)
            .await
            .unwrap();
        assert_eq!(ws.commits("j", &base).await.unwrap(), 0);
        let tried = ws
            .try_merge("j", commit.as_deref().unwrap(), "Merge")
            .await
            .unwrap();
        ws.advance("j", &tried).await.unwrap();
        assert_eq!(ws.commits("j", &base).await.unwrap(), 2);
        ws.deliver("j", &source, "feat/new", "main", None).await.unwrap();
        let show = Command::new("git")
            .args(["show", "feat/new:new.py"])
            .current_dir(&source)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&show.stdout), "x");
        assert_eq!(sh(&source, &["status", "-sb"]), before);
        assert!(!source.join("new.py").exists());
        for taken in ["feat/new", "feat"] {
            let result = ws.deliver("j", &source, taken, "main", None).await;
            assert!(matches!(result, Err(WorkspaceError::Source(_))), "{taken}: {result:?}");
        }
        for wrong in ["--upload-pack=x", "a..b", "x y"] {
            let result = ws.deliver("j", &source, wrong, "main", None).await;
            assert!(
                matches!(result, Err(WorkspaceError::Git(_)) | Err(WorkspaceError::Source(_))),
                "{wrong}: {result:?}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_result_is_delivered_again_only_if_nobody_touched_it() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join("new.py"), "x").unwrap();
        let (commit, ..) = ws
            .capture("j", "t", &contract(), |_| "feat: new".to_string(), None)
            .await
            .unwrap();
        let tried = ws
            .try_merge("j", commit.as_deref().unwrap(), "Merge")
            .await
            .unwrap();
        ws.advance("j", &tried).await.unwrap();
        let first = ws.deliver("j", &source, "feat/new", "main", None).await.unwrap();
        assert_eq!(first, ws.head("j", None).await.unwrap());
        assert_eq!(
            first,
            ws.deliver("j", &source, "feat/new", "main", Some(true))
                .await
                .unwrap()
        );
        sh(&source, &["branch", "-f", "feat/new", "main"]);
        let result = ws
            .deliver("j", &source, "feat/new", "main", Some(true))
            .await;
        match result {
            Err(WorkspaceError::Source(error)) => assert!(error.0.contains("already has a branch")),
            other => panic!("expected already branch error, got {other:?}"),
        }
        assert_eq!(
            sh(&source, &["rev-parse", "feat/new"]),
            sh(&source, &["rev-parse", "main"])
        );
        sh(&source, &["switch", "-q", "--orphan", "empty"]);
        let result = ws.deliver("j", &source, "empty", "main", None).await;
        match result {
            Err(WorkspaceError::Source(error)) => assert!(error.0.contains("already has a branch")),
            other => panic!("expected already branch error, got {other:?}"),
        }
    })
    .await;
}

fn key() -> String {
    format!("ghp_{}", "a1B2".repeat(9))
}

#[tokio::test]
async fn test_keys_are_found_whatever_a_file_looks_like() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let key = key();
        let tree = ws.open("j", "t").await.unwrap();
        let mut data = b"\x00\x01\x02".to_vec();
        data.extend_from_slice(key.as_bytes());
        fs::write(tree.join("data.bin"), data).unwrap();
        fs::write(tree.join("notes.txt"), format!("++ {key}\n")).unwrap();
        fs::write(tree.join("fine.txt"), "+++ b/other.py\n").unwrap();
        let mut fields = b"name\0".to_vec();
        fields.extend_from_slice(key.as_bytes());
        fields.push(0);
        fs::write(tree.join("fields.bin"), fields).unwrap();
        let mut wide = vec![0xFF, 0xFE];
        for unit in key.encode_utf16() {
            wide.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(tree.join("wide.txt"), wide).unwrap();
        let (commit, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(
            violation_paths(&violations),
            ["data.bin", "fields.bin", "notes.txt", "wide.txt"]
        );
        assert!(violations.iter().all(|violation| !violation.rule.contains(&key)));
    })
    .await;
}

#[tokio::test]
async fn test_a_key_as_the_name_of_a_file() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let key = key();
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join(format!("{key}.txt")), "harmless\n").unwrap();
        let (commit, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(violation_paths(&violations), ["[key removed].txt"]);
    })
    .await;
}

#[tokio::test]
async fn test_commits_that_would_publish_a_key() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let key = key();
        for where_ in ["message", "author", "nowhere"] {
            let tmp = tempfile::tempdir().unwrap();
            let source = make_source(tmp.path()).await;
            let ws = make_ws(tmp.path(), &source).await;
            let base = ws.head("j", None).await.unwrap();
            let tree = ws.open("j", "t").await.unwrap();
            fs::write(tree.join("a.py"), "x\n").unwrap();
            let author = Author {
                name: if where_ == "author" { key.clone() } else { "Ada".to_string() },
                email: "ada@x".to_string(),
            };
            let (commit, ..) = ws
                .capture(
                    "j",
                    "t",
                    &contract(),
                    |_| {
                        if where_ == "message" {
                            key.clone()
                        } else {
                            "x".to_string()
                        }
                    },
                    Some(&author),
                )
                .await
                .unwrap();
            let commit = commit.unwrap();
            let tried = ws.try_merge("j", &commit, "Merge").await.unwrap();
            ws.advance("j", &tried).await.unwrap();
            let head = ws.head("j", None).await.unwrap();
            let found = ws.keys("j", &base, &head).await.unwrap();
            let expected: Vec<String> = if where_ == "nowhere" {
                vec![]
            } else {
                vec![format!("commit {}", &commit[..10])]
            };
            assert_eq!(found, expected, "{where_}");
        }
    })
    .await;
}

async fn large_fixture(tmp: &Path) -> (Workspaces, String) {
    let source = make_source(tmp).await;
    let key = key();
    fs::write(
        source.join("cfg.txt"),
        format!("{key}\n{}", "x\n".repeat(200)),
    )
    .unwrap();
    sh(&source, &["add", "-A"]);
    sh(&source, &["commit", "-qm", "large"]);
    let mut ws = Workspaces::new(tmp.join("other"));
    fs::create_dir_all(&ws.root).unwrap();
    let base = ws.create("j", &source).await.unwrap();
    ws.max_file_size = 100;
    (ws, base)
}

async fn large_change(ws: &Workspaces, key: &str, text: Option<&str>, task: &str) -> String {
    let file = ws.open("j", task).await.unwrap().join("cfg.txt");
    fs::remove_file(&file).unwrap();
    if let Some(text) = text {
        fs::write(&file, text.replace("KEY", key)).unwrap();
    }
    let (commit, ..) = ws
        .capture("j", task, &contract(), |_| "x".to_string(), None)
        .await
        .unwrap();
    merge(ws, commit.as_deref().unwrap()).await;
    ws.head("j", None).await.unwrap()
}

#[tokio::test]
async fn test_a_key_in_a_file_that_was_too_large_to_be_shown() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let key = key();
        for (text, shown) in [
            (Some("KEY\n"), "holds a key"),
            (Some("clean\n"), "too large"),
            (None, "too large"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let (mut ws, base) = large_fixture(tmp.path()).await;
            let head = large_change(&ws, &key, text, "t").await;
            let view = ws.shown("j", &base, &head).await.unwrap();
            assert_eq!(view.missing.get("cfg.txt").map(String::as_str), Some(shown));
            assert_eq!(ws.keys("j", &base, &head).await.unwrap(), ["cfg.txt"]);
            ws.searched = 100;
            let found = ws.keys("j", &base, &head).await.unwrap();
            if text == Some("KEY\n") {
                assert!(found[0].starts_with("cfg.txt"), "{found:?}");
            } else {
                assert!(
                    found[0].starts_with("cfg.txt (too large"),
                    "{found:?}"
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_only_what_is_sent_is_searched() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let key = key();
        let (ws, base) = large_fixture(tmp.path()).await;
        let tree = ws.open("j", "first").await.unwrap();
        fs::write(tree.join("a.py"), "x\n").unwrap();
        let (commit, ..) = ws
            .capture("j", "first", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        merge(&ws, commit.as_deref().unwrap()).await;
        let before = ws.head("j", None).await.unwrap();
        let after = large_change(&ws, &key, Some("clean\n"), "t").await;
        assert_eq!(ws.keys("j", &base, &before).await.unwrap(), Vec::<String>::new());
        assert_eq!(ws.keys("j", &base, &after).await.unwrap(), ["cfg.txt"]);
    })
    .await;
}

#[tokio::test]
async fn test_a_refresh_never_replaces_a_file_of_the_worker() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let base = ws.open("j", "base").await.unwrap();
        fs::write(base.join(".gitignore"), "*.log\n").unwrap();
        let (commit, ..) = ws
            .capture("j", "base", &contract(), |_| "base".to_string(), None)
            .await
            .unwrap();
        merge(&ws, commit.as_deref().unwrap()).await;
        for name in ["ahead", "behind"] {
            let tree = ws.open("j", name).await.unwrap();
            fs::write(tree.join("own.log"), "mine").unwrap();
        }
        fs::write(ws.tree("j", "ahead").join("mine.py"), "x = 1\n").unwrap();
        ws.capture("j", "ahead", &contract(), |_| "mine".to_string(), None)
            .await
            .unwrap();
        let other = ws.open("j", "other").await.unwrap();
        fs::write(other.join(".gitignore"), "").unwrap();
        fs::write(other.join("own.log"), "theirs").unwrap();
        let (commit, ..) = ws
            .capture("j", "other", &contract(), |_| "other".to_string(), None)
            .await
            .unwrap();
        merge(&ws, commit.as_deref().unwrap()).await;
        for name in ["ahead", "behind"] {
            let head = ws.head("j", Some(name)).await.unwrap();
            let result = ws.refresh("j", name, None).await;
            match result {
                Err(WorkspaceError::InTheWay(error)) => assert!(error.0.contains("own.log"), "{error}"),
                other => panic!("expected InTheWay, got {other:?}"),
            }
            let tree = ws.tree("j", name);
            assert_eq!(fs::read_to_string(tree.join("own.log")).unwrap(), "mine");
            assert_eq!(
                fs::read_to_string(tree.join(".gitignore")).unwrap(),
                "*.log\n"
            );
            assert_eq!(ws.head("j", Some(name)).await.unwrap(), head);
            assert_eq!(sh(&tree, &["status", "--porcelain"]), "");
        }
    })
    .await;
}

async fn behind_fixture(tmp: &Path) -> (Workspaces, PathBuf) {
    let source = make_source(tmp).await;
    let ws = make_ws(tmp, &source).await;
    let base = ws.open("j", "base").await.unwrap();
    fs::write(base.join(".gitignore"), "*.log\n").unwrap();
    fs::write(base.join("old.py"), "old\n").unwrap();
    let (commit, ..) = ws
        .capture("j", "base", &contract(), |_| "base".to_string(), None)
        .await
        .unwrap();
    merge(&ws, commit.as_deref().unwrap()).await;
    let mine = ws.open("j", "mine").await.unwrap();
    fs::write(mine.join("mine.py"), "x = 1\n").unwrap();
    ws.capture("j", "mine", &contract(), |_| "mine".to_string(), None)
        .await
        .unwrap();
    let other = ws.open("j", "other").await.unwrap();
    fs::write(other.join("app.py"), "x = 'theirs'\n").unwrap();
    fs::remove_file(other.join("old.py")).unwrap();
    fs::create_dir(other.join("new")).unwrap();
    fs::write(other.join("new/a.py"), "whole file\n").unwrap();
    fs::write(other.join("new/b.py"), "half a file\n").unwrap();
    fs::write(other.join("own.log"), "theirs").unwrap();
    fs::write(other.join(".gitignore"), "").unwrap();
    let (commit, ..) = ws
        .capture("j", "other", &contract(), |_| "other".to_string(), None)
        .await
        .unwrap();
    merge(&ws, commit.as_deref().unwrap()).await;
    (ws, mine)
}

#[tokio::test]
async fn test_a_refresh_that_was_killed_is_undone() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let (mut ws, behind) = behind_fixture(tmp.path()).await;
        let before = sh(&behind, &["rev-parse", "HEAD"]);
        let hook_behind = behind.clone();
        let lock = ws.repo("j").join("worktrees/mine/index.lock");
        ws.git_hook = Some(hook(move |args, cwd, ok, author| {
            if args.first().and_then(|arg| arg.to_str()) == Some("merge") {
                fs::write(hook_behind.join("app.py"), "x = 'the").unwrap();
                fs::remove_file(hook_behind.join("old.py")).unwrap();
                fs::create_dir_all(hook_behind.join("new")).unwrap();
                fs::write(hook_behind.join("new/a.py"), "whole file\n").unwrap();
                fs::write(hook_behind.join("new/b.py"), "half a").unwrap();
                fs::write(&lock, "").unwrap();
                Box::pin(async {
                    std::future::pending::<Result<Vec<u8>, GitError>>().await
                })
            } else {
                real_hook(args, cwd, ok, author)
            }
        }));
        fs::write(behind.join("own.log"), "mine").unwrap();
        let timed = tokio::time::timeout(
            Duration::from_secs(1),
            ws.refresh("j", "mine", None),
        )
        .await;
        assert!(timed.is_err());
        ws.git_hook = None;
        let again = Workspaces::new(&ws.root);
        again.recover("j").await.unwrap();
        assert_eq!(sh(&behind, &["rev-parse", "HEAD"]), before);
        assert_eq!(sh(&behind, &["status", "--porcelain"]), "");
        assert_eq!(
            fs::read_to_string(behind.join("app.py")).unwrap(),
            "x = 1\n"
        );
        assert!(behind.join("mine.py").exists());
        assert_eq!(
            fs::read_to_string(behind.join("own.log")).unwrap(),
            "mine",
            "a file of the worker, although the update has one of that name"
        );
        fs::remove_file(behind.join("own.log")).unwrap();
        assert_eq!(again.refresh("j", "mine", None).await.unwrap(), Vec::<String>::new());
        assert_eq!(
            fs::read_to_string(behind.join("new/b.py")).unwrap(),
            "half a file\n"
        );
        again.recover("j").await.unwrap();
        assert!(
            behind.join("new/b.py").exists(),
            "nothing to undo any more"
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_refresh_that_was_finished_is_not_undone() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let (ws, behind) = behind_fixture(tmp.path()).await;
        ws.refresh("j", "mine", None).await.unwrap();
        let head = sh(&behind, &["rev-parse", "HEAD"]).trim().to_string();
        Workspaces::mark(&ws.marker("j", "mine"), &head).unwrap();
        ws.recover("j").await.unwrap();
        assert!(behind.join("new/a.py").exists());
        assert!(!ws.marker("j", "mine").exists());
    })
    .await;
}

#[tokio::test]
async fn test_undoing_never_leaves_the_worktree() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let (ws, behind) = behind_fixture(tmp.path()).await;
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("a.py"), "whole file\n").unwrap();
        symlink(&elsewhere, behind.join("new")).unwrap();
        let head = ws.head("j", None).await.unwrap();
        Workspaces::mark(&ws.marker("j", "mine"), &head).unwrap();
        ws.recover("j").await.unwrap();
        assert!(elsewhere.join("a.py").exists());
        assert!(!ws.marker("j", "mine").exists());
    })
    .await;
}

#[tokio::test]
async fn test_a_branch_that_only_points_to_another_one_is_left_alone() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        sh(
            &source,
            &["symbolic-ref", "refs/heads/feat/new", "refs/heads/missing"],
        );
        let result = ws
            .deliver("j", &source, "feat/new", "main", Some(true))
            .await;
        match result {
            Err(WorkspaceError::Source(error)) => assert!(error.0.contains("already has a branch")),
            other => panic!("expected already branch error, got {other:?}"),
        }
        assert_eq!(
            sh(&source, &["symbolic-ref", "refs/heads/feat/new"]),
            "refs/heads/missing\n"
        );
        assert_eq!(
            sh(&source, &["for-each-ref", "--format=%(refname)"]),
            "refs/heads/main\n"
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_huge_file_is_refused_before_it_is_read() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let mut ws = make_ws(tmp.path(), &source).await;
        let saw_blob = Rc::new(std::cell::Cell::new(false));
        let seen = saw_blob.clone();
        ws.git_hook = Some(hook(move |args, cwd, ok, author| {
            let owned = arg_texts(&args);
            if owned.first().map(String::as_str) == Some("cat-file")
                && owned.get(1).map(String::as_str) == Some("blob")
            {
                seen.set(true);
                return Box::pin(async { Err(GitError("read a blob".to_string())) });
            }
            Box::pin(async move {
                let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
                git_raw_command(&refs, &cwd, Some(&ok), author.as_ref()).await
            })
        }));
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join("big.txt"), "x".repeat(5_000_001)).unwrap();
        let (commit, _, violations, _) = ws
            .capture("j", "t", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        assert!(!saw_blob.get());
        assert!(commit.is_none());
        assert_eq!(violation_paths(&violations), ["big.txt"]);
    })
    .await;
}

#[tokio::test]
async fn test_only_lines_that_were_not_there_count() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let key = key();
        let fillers = [
            String::new(),
            "old\n".repeat(2_000_000),
            format!("{}\n", "x".repeat(7_000_000)),
        ];
        let cases = [
            ("a\n{key}\nb\n", "c\n{key}\nb\n", false),
            ("a\n{key}\nb\n", "a\nb\n", false),
            ("a\n{key}", "{key}\na\n", false),
            ("a\n{key}\nb\n", "a\n{key}\n{key}\nb\n", true),
            ("a\n{key}\nb\n", "a\n+ {key}\nb\n", true),
            ("a\nb\n", "a\n{key}\nb\n", true),
            ("a\n{key} and more", "a\n{key}", true),
        ];
        for filler in &fillers {
            for (old, new, found) in cases {
                let tmp = tempfile::tempdir().unwrap();
                let source = make_source(tmp.path()).await;
                let old = old.replace("{key}", &key);
                let new = new.replace("{key}", &key);
                fs::write(source.join("f"), format!("{filler}{old}")).unwrap();
                sh(&source, &["add", "-A"]);
                sh(&source, &["commit", "-qm", "f"]);
                let mut ws = Workspaces::new(tmp.path().join("trees"));
                fs::create_dir_all(&ws.root).unwrap();
                ws.create("k", &source).await.unwrap();
                let tree = ws.open("k", "t").await.unwrap();
                let read = Rc::new(RefCell::new(Vec::new()));
                ws.git_hook = Some(watching_hook(read.clone()));
                fs::write(tree.join("f"), &new).unwrap();
                let (commit, _, violations, _) = ws
                    .capture("k", "t", &contract(), |_| "x".to_string(), None)
                    .await
                    .unwrap();
                assert_eq!(commit.is_none(), found, "filler {found} case {old:?}");
                let expected: Vec<String> = if found {
                    vec!["f".to_string()]
                } else {
                    vec![]
                };
                assert_eq!(violation_paths(&violations), expected);
                let largest = read.borrow().iter().copied().max().unwrap_or(0);
                assert!(largest < 10_000, "the old file was read as a whole: {largest}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_what_a_new_file_replaces_is_never_read() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        fs::create_dir(source.join("data")).unwrap();
        for name in ["gone", "data/huge"] {
            fs::write(source.join(name), "old\n".repeat(2_000_000)).unwrap();
        }
        sh(&source, &["add", "-A"]);
        sh(
            &source,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{},module", "1".repeat(40)),
            ],
        );
        sh(&source, &["commit", "-qm", "huge"]);
        let mut ws = Workspaces::new(tmp.path().join("trees"));
        fs::create_dir_all(&ws.root).unwrap();
        ws.create("k", &source).await.unwrap();
        let tree = ws.open("k", "t").await.unwrap();
        let read = Rc::new(RefCell::new(Vec::new()));
        ws.git_hook = Some(watching_hook(read.clone()));
        fs::remove_file(tree.join("gone")).unwrap();
        fs::remove_file(tree.join("data/huge")).unwrap();
        for name in ["data", "module"] {
            fs::remove_dir(tree.join(name)).unwrap();
            fs::write(tree.join(name), "small\n").unwrap();
        }
        let (commit, changes, violations, _) = ws
            .capture("k", "t", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_some());
        assert_eq!(
            change_paths(&changes),
            ["data", "data/huge", "gone", "module"]
        );
        assert!(violations.is_empty());
        fs::write(tree.join("module"), key()).unwrap();
        let (commit, _, violations, _) = ws
            .capture("k", "t", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(violation_paths(&violations), ["module"]);
        let largest = read.borrow().iter().copied().max().unwrap_or(0);
        assert!(largest < 10_000, "an old file was read as a whole: {largest}");
    })
    .await;
}

#[tokio::test]
async fn test_a_refresh_only_takes_what_both_sides_committed() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let base = ws.open("j", "base").await.unwrap();
        fs::write(base.join(".gitignore"), "*.log\n").unwrap();
        let (commit, ..) = ws
            .capture("j", "base", &contract(), |_| "base".to_string(), None)
            .await
            .unwrap();
        merge(&ws, commit.as_deref().unwrap()).await;
        let mine = ws.open("j", "mine").await.unwrap();
        fs::write(mine.join("app.py"), "x = 'mine'\n").unwrap();
        fs::write(mine.join("own.log"), "x".repeat(5_000_001)).unwrap();
        ws.capture("j", "mine", &contract(), |_| "mine".to_string(), None)
            .await
            .unwrap();
        let other = ws.open("j", "other").await.unwrap();
        fs::write(other.join("app.py"), "x = 'other'\n").unwrap();
        fs::write(other.join(".gitignore"), "").unwrap();
        let (commit, ..) = ws
            .capture("j", "other", &contract(), |_| "other".to_string(), None)
            .await
            .unwrap();
        merge(&ws, commit.as_deref().unwrap()).await;
        assert_eq!(ws.refresh("j", "mine", None).await.unwrap(), ["app.py"]);
        assert!(ws.is_current("j", "mine").await.unwrap());
        assert_eq!(
            sh(&mine, &["status", "--porcelain"]),
            "?? own.log\n",
            "the worker's own file is still there"
        );
        assert!(
            !sh(&mine, &["log", "--name-only", "--format=", "HEAD"]).contains("own.log")
        );
        let text = fs::read_to_string(mine.join("app.py")).unwrap();
        assert!(text.contains("<<<<<<< HEAD\nx = 'mine'\n"));
        assert!(text.contains("x = 'other'\n>>>>>>> "));
        let (commit, _, violations, _) = ws
            .capture("j", "mine", &contract(), |_| "x".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(violation_paths(&violations), ["own.log"]);
        assert_eq!(
            ws.refresh("j", "mine", None).await.unwrap(),
            Vec::<String>::new(),
            "a second time there is nothing to do"
        );
    })
    .await;
}

#[tokio::test]
async fn test_files_that_only_become_too_big_together() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let mut ws = make_ws(tmp.path(), &source).await;
        let base_tree = ws.open("j", "base").await.unwrap();
        let mut initial = String::new();
        for n in 0..370_000 {
            initial.push_str(&format!("line {n}\n"));
        }
        fs::write(base_tree.join("big.txt"), initial).unwrap();
        let (commit, ..) = ws
            .capture("j", "base", &contract(), |_| "base".to_string(), None)
            .await
            .unwrap();
        merge(&ws, commit.as_deref().unwrap()).await;
        let edit = |tree: &Path, where_: usize| {
            let old = fs::read_to_string(tree.join("big.txt")).unwrap();
            let mut lines: Vec<String> = old.lines().map(String::from).collect();
            let inserted: Vec<String> = (0..60_000)
                .map(|_| format!("new {where_}"))
                .collect();
            lines.splice(where_..where_, inserted);
            fs::write(tree.join("big.txt"), lines.join("\n") + "\n").unwrap();
        };
        let mut commits = Vec::new();
        for (name, where_) in [("a", 10), ("b", 369_000)] {
            let tree = ws.open("j", name).await.unwrap();
            edit(&tree, where_);
            let (commit, _, violations, _) = ws
                .capture("j", name, &contract(), |_| "more".to_string(), None)
                .await
                .unwrap();
            assert!(commit.is_some());
            assert!(violations.is_empty());
            commits.push(commit.unwrap());
        }
        assert!(merge(&ws, &commits[0]).await.too_big.is_empty());
        let both = ws.try_merge("j", &commits[1], "merge").await.unwrap();
        assert_eq!((both.conflicts, both.too_big), (Vec::<String>::new(), vec!["big.txt".to_string()]));
        assert_eq!(
            ws.refresh("j", "b", None).await.unwrap(),
            Vec::<String>::new()
        );
        assert!(!ws.is_current("j", "b").await.unwrap());
        let root = ws.root.clone();
        ws.git_hook = Some(hook(move |args, cwd, ok, author| {
            if args.first().and_then(|arg| arg.to_str()) == Some("ls-tree") {
                let root = root.clone();
                let cwd = cwd.clone();
                let tree = args
                    .get(2)
                    .and_then(|arg| arg.to_str())
                    .unwrap()
                    .to_string();
                Box::pin(async move {
                    let check = Workspaces::new(root);
                    let got = check.too_big(&cwd, "HEAD", &tree).await.unwrap();
                    assert_eq!(got, ["big.txt"]);
                    std::future::pending::<Result<Vec<u8>, GitError>>().await
                })
            } else {
                real_hook(args, cwd, ok, author)
            }
        }));
        let timed = tokio::time::timeout(
            Duration::from_secs(1),
            ws.refresh("j", "b", None),
        )
        .await;
        assert!(timed.is_err());
        let tree = ws.tree("j", "b");
        assert_eq!(sh(&tree, &["status", "--porcelain"]), "");
        assert_eq!(
            sh(&tree, &["rev-parse", "HEAD"]).trim(),
            commits[1],
            "the merge stayed in the history"
        );
    })
    .await;
}

#[tokio::test]
async fn test_leftovers_of_killed_git_processes_do_not_stop_the_work() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let done = ws.open("j", "done").await.unwrap();
        fs::write(done.join("app.py"), "x = 3\n").unwrap();
        ws.open("j", "half").await.unwrap();
        let admin = ws.repo("j").join("worktrees");
        fs::write(admin.join("half/locked"), "initializing").unwrap();
        fs::remove_file(ws.tree("j", "half").join("app.py")).unwrap();
        fs::write(admin.join("done/index.lock"), "").unwrap();
        fs::write(ws.repo("j").join("refs/heads/x.lock"), "").unwrap();
        let error = ws
            .capture("j", "done", &contract(), |_| "change".to_string(), None)
            .await
            .unwrap_err();
        assert!(error.0.contains("index.lock"), "{error}");
        ws.recover("j").await.unwrap();
        let (commit, changes, ..) = ws
            .capture("j", "done", &contract(), |_| "change".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_some());
        assert_eq!(change_paths(&changes), ["app.py"]);
        let half = ws.open("j", "half").await.unwrap();
        assert_eq!(fs::read_to_string(half.join("app.py")).unwrap(), "x = 1\n");
        ws.recover("unknown").await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn test_a_cancelled_task_waits_for_its_git() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let mut ws = make_ws(tmp.path(), &source).await;
        let root = ws.root.clone();
        let timed = tokio::time::timeout(
            Duration::from_millis(100),
            git(
                &["-c", "alias.slow=!sleep 0.3; touch done", "slow"],
                &root,
                None,
                None,
            ),
        )
        .await;
        assert!(timed.is_err());

        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join("app.py"), "x = 2\n").unwrap();
        let slow_root = root.clone();
        ws.git_hook = Some(hook(move |args, cwd, ok, author| {
            if args.first().and_then(|arg| arg.to_str()) == Some("write-tree") {
                let slow_root = slow_root.clone();
                Box::pin(async move {
                    git_raw_command(
                        &[
                            "-c",
                            "alias.slow=!sleep 0.4; touch lock-done",
                            "slow",
                        ],
                        &slow_root,
                        None,
                        None,
                    )
                    .await?;
                    real_future(args, cwd, ok, author).await
                })
            } else {
                real_hook(args, cwd, ok, author)
            }
        }));
        let timed = tokio::time::timeout(
            Duration::from_millis(100),
            ws.capture("j", "t", &contract(), |_| "m".to_string(), None),
        )
        .await;
        assert!(timed.is_err());
        let blocked = tokio::time::timeout(
            Duration::from_millis(50),
            ws.open("j", "another"),
        )
        .await;
        assert!(
            blocked.is_err(),
            "the job lock stays held until a started git command ends"
        );
        assert!(!root.join("lock-done").exists());
        let mut waited = 0;
        while (!root.join("lock-done").exists() || !root.join("done").exists()) && waited < 200 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            waited += 1;
        }
        assert!(root.join("done").exists());
        assert!(root.join("lock-done").exists());
        tokio::time::sleep(Duration::from_millis(50)).await;
        ws.git_hook = None;
        let (commit, ..) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_some());
    })
    .await;
}

#[tokio::test]
async fn test_commits_carry_the_name_the_person_uses_in_this_repository() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let spaces = Workspaces::new(tmp.path().join("others"));
        fs::create_dir_all(&spaces.root).unwrap();
        sh(&source, &["config", "user.name", "Lea at work"]);
        spaces.create("j", &source).await.unwrap();
        let tree = spaces.open("j", "t").await.unwrap();
        fs::write(tree.join("new.py"), "x").unwrap();
        let (commit, ..) = spaces
            .capture("j", "t", &contract(), |_| "feat: new".to_string(), None)
            .await
            .unwrap();
        let shown = spaces
            .bare(
                "j",
                &[
                    "show",
                    "-s",
                    "--format=%an <%ae> %cn",
                    commit.as_deref().unwrap(),
                ],
                None,
            )
            .await
            .unwrap();
        assert_eq!(shown, "Lea at work <lea@example.org> Lea at work\n");
        let _guard = EnvGuard::set("GIT_CONFIG_GLOBAL", "/dev/null");
        let result = spaces.create("k", &source).await;
        match result {
            Err(WorkspaceError::Source(error)) => assert!(error.0.contains("user.name"), "{error}"),
            other => panic!("expected source error, got {other:?}"),
        }
        assert!(!spaces.repo("k").exists());
    })
    .await;
}

#[tokio::test]
async fn test_git_never_runs_without_the_guard_that_ends_it_with_the_office() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let empty = tmp.path().join("empty-path");
        fs::create_dir_all(&empty).unwrap();
        let _guard = EnvGuard::set("PATH", &empty);
        let error = git(&["status"], &ws.root, None, None)
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(error.0.contains("setpriv"), "{error}");
        assert!(missing_tools().contains(&"setpriv"));
    })
    .await;
}

#[tokio::test]
async fn test_the_person_is_looked_up_in_their_project_wherever_the_office_was_started() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let other = tmp.path().join("other");
        for (repo, name) in [(&source, "Lea"), (&other, "Somebody else")] {
            sh(
                tmp.path(),
                &["init", "-q", &repo.to_string_lossy()],
            );
            sh(repo, &["config", "user.name", name]);
        }
        let _guard = EnvGuard::set("GIT_DIR", other.join(".git"));
        assert_eq!(person(&source).await.unwrap().name, "Lea");
    })
    .await;
}

#[tokio::test]
async fn test_a_computer_without_git() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let empty = tmp.path().join("empty-path");
        fs::create_dir_all(&empty).unwrap();
        let _guard = EnvGuard::set("PATH", &empty);
        let error = person(&source).await.unwrap_err();
        assert!(matches!(error, WorkspaceError::Git(_)));
        assert!(error.to_string().contains("git could not be started"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn test_problems_of_git_are_not_taken_for_a_missing_name() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let config = source.join(".git/config");
        let mut file = fs::OpenOptions::new().append(true).open(config).unwrap();
        use std::io::Write;
        file.write_all(b"[broken\n").unwrap();
        let error = person(&source).await.unwrap_err();
        assert!(matches!(error, WorkspaceError::Git(_)));
        assert!(error.to_string().contains("bad config"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn test_the_person_is_the_committer_even_if_they_commit_for_others() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        for named in [
            Some(Author {
                name: "Ada (m)".to_string(),
                email: "ada@ai-council.invalid".to_string(),
            }),
            None,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let source = make_source(tmp.path()).await;
            let _name = EnvGuard::set("GIT_AUTHOR_NAME", "Tim");
            let _email = EnvGuard::set("GIT_AUTHOR_EMAIL", "tim@example.org");
            for (key, value) in [
                ("author.name", "Kim"),
                ("author.email", "kim@x"),
                ("committer.email", "lea@work"),
            ] {
                sh(&source, &["config", key, value]);
            }
            let spaces = Workspaces::new(tmp.path().join("others"));
            fs::create_dir_all(&spaces.root).unwrap();
            spaces.create("j", &source).await.unwrap();
            let tree = spaces.open("j", "t").await.unwrap();
            fs::write(tree.join("new.py"), "x").unwrap();
            let (commit, ..) = spaces
                .capture(
                    "j",
                    "t",
                    &contract(),
                    |_| "feat: new".to_string(),
                    named.as_ref(),
                )
                .await
                .unwrap();
            let shown = spaces
                .bare(
                    "j",
                    &[
                        "show",
                        "-s",
                        "--format=%an <%ae>|%cn <%ce>",
                        commit.as_deref().unwrap(),
                    ],
                    None,
                )
                .await
                .unwrap();
            let author = match &named {
                Some(author) => format!("{} <{}>", author.name, author.email),
                None => "Lea <lea@work>".to_string(),
            };
            assert_eq!(shown, format!("{author}|Lea <lea@work>\n"));
        }
    })
    .await;
}


#[test]
fn test_workspaces_root_resolves_parent_segments_through_missing_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let expected = fs::canonicalize(tmp.path()).unwrap().join("trees");
    let ws = Workspaces::new(tmp.path().join("missing/../trees"));
    assert_eq!(ws.root, expected);
}

#[tokio::test]
async fn test_a_non_utf8_path_is_refused_as_unprintable() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join(OsString::from_vec(b"x\xff.py".to_vec())), "x").unwrap();
        let (commit, changes, violations, _) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(change_paths(&changes), ["x\u{fffd}.py"]);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert_eq!(violations[0].path, "'x\\udcff.py'");
        assert_eq!(violations[0].rule, "unprintable characters in the path");
        assert_eq!(ws.commits("j", &ws.head("j", None).await.unwrap()).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn test_distinct_unprintable_paths_keep_their_own_violation() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join(OsString::from_vec(b"x\xff.py".to_vec())), "x").unwrap();
        fs::write(tree.join(OsString::from_vec(b"x\xfe.py".to_vec())), "x").unwrap();
        let (commit, changes, violations, _) = ws
            .capture("j", "t", &contract(), |_| "m".to_string(), None)
            .await
            .unwrap();
        assert!(commit.is_none());
        assert_eq!(change_paths(&changes).len(), 2);
        let mut paths = violation_paths(&violations);
        paths.sort();
        assert_eq!(paths, ["'x\\udcfe.py'", "'x\\udcff.py'"]);
        assert!(
            violations
                .iter()
                .all(|violation| violation.rule == "unprintable characters in the path")
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_cancelled_merge_removes_its_scratch_worktree() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let mut ws = make_ws(tmp.path(), &source).await;
        let tree = ws.open("j", "t").await.unwrap();
        fs::write(tree.join("app.py"), "x = 2\n").unwrap();
        let (commit, ..) = ws
            .capture("j", "t", &contract(), |_| "change".to_string(), None)
            .await
            .unwrap();
        let commit = commit.unwrap();
        let name = format!("merge-{}", &commit[..commit.len().min(16)]);
        let scratch = ws.tree("j", &name);
        let admin = ws.repo("j").join("worktrees").join(&name);
        let root = ws.root.clone();
        let hook_root = root.clone();
        let touch = format!("touch {}", root.join("merge-done").display());
        let alias = format!("alias.slow=!sleep 0.4; {touch}");
        ws.git_hook = Some(hook(move |args, cwd, ok, author| {
            let refs = arg_texts(&args);
            if refs.first().map(String::as_str) == Some("merge") {
                let root = hook_root.clone();
                let alias = alias.clone();
                Box::pin(async move {
                    git_raw_command(&["-c", &alias, "slow"], &root, None, None).await?;
                    real_future(args, cwd, ok, author).await
                })
            } else {
                real_hook(args, cwd, ok, author)
            }
        }));
        for attempt in 0..2 {
            let _ = fs::remove_file(root.join("merge-done"));
            let timed = tokio::time::timeout(
                Duration::from_millis(100),
                ws.try_merge("j", &commit, "merge"),
            )
            .await;
            assert!(timed.is_err(), "attempt {attempt}");
            assert!(scratch.exists(), "cleanup waits for the running git");
            let mut waited = 0;
            while (!root.join("merge-done").exists() || scratch.exists() || admin.exists())
                && waited < 250
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
                waited += 1;
            }
            assert!(root.join("merge-done").exists());
            assert!(!scratch.exists(), "attempt {attempt}: scratch worktree left behind");
            assert!(!admin.exists(), "attempt {attempt}: worktree admin left behind");
        }
        ws.git_hook = None;
        let result = ws.try_merge("j", &commit, "merge").await.unwrap();
        assert_ne!(result.new, result.old);
    })
    .await;
}

#[tokio::test]
async fn test_distinct_unprintable_names_of_key_files_are_both_reported() {
    local(async {
        let _serial = serial().await;
        ensure_person();
        let tmp = tempfile::tempdir().unwrap();
        let source = make_source(tmp.path()).await;
        let ws = make_ws(tmp.path(), &source).await;
        let base = ws.head("j", None).await.unwrap();
        let key = key();
        let tree = ws.open("j", "t").await.unwrap();
        for byte in [0xffu8, 0xfe] {
            let mut name = key.as_bytes().to_vec();
            name.push(byte);
            name.extend_from_slice(b".txt");
            fs::write(tree.join(OsString::from_vec(name)), "harmless\n").unwrap();
        }
        sh(&tree, &["add", "-A"]);
        sh(&tree, &["commit", "-qm", "keys"]);
        let head = ws.head("j", Some("t")).await.unwrap();
        let found = ws.keys("j", &base, &head).await.unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found
                .iter()
                .all(|path| path.starts_with("[key removed]") && path.ends_with(".txt")),
            "{found:?}"
        );
    })
    .await;
}
