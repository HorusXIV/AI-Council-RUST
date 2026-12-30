mod common;

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use ai_council::benchmark::tasks::{BenchTask, load, project, text_files};
use ai_council::config::project_root;
use serde_json::Value;
use tokio::task::LocalSet;

const ABOUT: &str = r#"title = "T"
kind = "fix"
difficulty = "easy"
objective = "o"
specification = "s"
paths = ["a/**"]
check = "true"
"#;

fn make_tasks(tmp: &Path) -> PathBuf {
    let folder = tmp.join("tasks");
    for name in ["two", "one", "three"] {
        let repo = folder.join(name).join("repo");
        fs::create_dir_all(repo.join("a")).unwrap();
        fs::write(folder.join(name).join("task.toml"), ABOUT).unwrap();
        fs::write(repo.join("a").join("x.py"), format!("{name}\n")).unwrap();
        fs::write(repo.join("README"), "é").unwrap();
    }
    fs::create_dir_all(folder.join("no task")).unwrap();
    folder
}

fn git_full(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(folder)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

struct EnvGuard {
    key: &'static str,
    old: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let old = env::var_os(key);
        unsafe {
            env::set_var(key, value);
        }
        EnvGuard { key, old }
    }

    fn remove(key: &'static str) -> Self {
        let old = env::var_os(key);
        unsafe {
            env::remove_var(key);
        }
        EnvGuard { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.old {
            Some(old) => unsafe {
                env::set_var(self.key, old);
            },
            None => unsafe {
                env::remove_var(self.key);
            },
        }
    }
}

#[test]
fn test_load() {
    let tmp = tempfile::tempdir().unwrap();
    let tasks = make_tasks(tmp.path());
    let found = load(&tasks, None).unwrap();
    let names: Vec<&str> = found.iter().map(|task| task.name.as_str()).collect();
    assert_eq!(names, ["one", "three", "two"]);
    assert_eq!(found[0].folder, tasks.join("one"));
    assert_eq!(found[0].kind, "fix");
    assert_eq!(found[0].paths, ["a/**"]);
    assert_eq!(found[0].check, "true");
    let filtered = load(&tasks, Some(&["two", "one", "two"])).unwrap();
    let names: Vec<&str> = filtered.iter().map(|task| task.name.as_str()).collect();
    assert_eq!(names, ["one", "two"]);
}

#[test]
fn test_the_real_ones_can_be_loaded() {
    let root = project_root();
    let found = load(&root.join("benchmark").join("tasks"), None).unwrap();
    assert_eq!(found.len(), 20);
    assert!(found.iter().any(|task| task.name == "parse-duration"));

    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/benchmark/reference.json")).unwrap();
    let expected = fixture["tasks"].as_array().unwrap();
    assert_eq!(found.len(), expected.len());
    for (task, item) in found.iter().zip(expected) {
        assert_eq!(task.name, item["name"].as_str().unwrap());
        assert_eq!(task.folder, root.join("benchmark").join("tasks").join(&task.name));
        assert_eq!(task.title, item["title"].as_str().unwrap());
        assert_eq!(task.kind, item["kind"].as_str().unwrap());
        assert_eq!(task.difficulty, item["difficulty"].as_str().unwrap());
        assert_eq!(task.objective, item["objective"].as_str().unwrap());
        assert_eq!(task.specification, item["specification"].as_str().unwrap());
        let paths: Vec<&str> = item["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap())
            .collect();
        assert_eq!(task.paths, paths);
        assert_eq!(task.check, item["check"].as_str().unwrap());
    }
}

#[test]
fn test_what_cannot_be_loaded() {
    let tmp = tempfile::tempdir().unwrap();
    let tasks = make_tasks(tmp.path());
    let error = load(&tasks, Some(&["nine", "one", "four"])).unwrap_err();
    assert!(
        (error.contains("four") && error.contains("nine"))
            || (error.contains("nine") && error.contains("four")),
        "{error}"
    );
    fs::write(
        tasks.join("two").join("task.toml"),
        ABOUT.replace("easy", "impossible"),
    )
    .unwrap();
    let error = load(&tasks, None).unwrap_err();
    assert!(error.contains("two"), "{error}");
    fs::write(tasks.join("two").join("task.toml"), "= broken").unwrap();
    let error = load(&tasks, None).unwrap_err();
    assert!(error.contains("two"), "{error}");
}

#[test]
fn test_text_files() {
    let tmp = tempfile::tempdir().unwrap();
    for name in [
        "b/x.py",
        "a.txt",
        ".git/config",
        "b/__pycache__/x.pyc",
        ".venv/y",
        "b/.hidden",
    ] {
        let path = tmp.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, name).unwrap();
    }
    fs::write(tmp.path().join("picture"), [0xff, 0xfe, 0x00]).unwrap();
    symlink("/etc/passwd", tmp.path().join("link")).unwrap();
    symlink(tmp.path().join("b"), tmp.path().join("folder")).unwrap();
    let files = text_files(tmp.path()).unwrap();
    let got: Vec<(String, String)> = files.into_iter().collect();
    let expected: BTreeMap<String, String> = [
        ("a.txt", "a.txt"),
        ("b/.hidden", "b/.hidden"),
        ("b/x.py", "b/x.py"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();
    assert_eq!(got, expected.into_iter().collect::<Vec<_>>());
}

#[tokio::test]
async fn test_a_project() {
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let tasks = make_tasks(tmp.path());
            let hostile = tmp.path().join("home");
            fs::create_dir_all(hostile.join("hooks")).unwrap();
            let hook = hostile.join("hooks").join("pre-commit");
            fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(
                hostile.join(".gitconfig"),
                format!(
                    "[core]\n\thooksPath = {}/hooks\n[commit]\n\tgpgsign = true\n",
                    hostile.display()
                ),
            )
            .unwrap();
            let _home = EnvGuard::set("HOME", &hostile);
            let _global = EnvGuard::remove("GIT_CONFIG_GLOBAL");
            let _xdg = EnvGuard::remove("XDG_CONFIG_HOME");

            let found = load(&tasks, Some(&["one"])).unwrap();
            let task: &BenchTask = &found[0];
            let folder = tmp.path().join("new").join("shop");
            let returned = project(task, &folder).await.unwrap();
            assert_eq!(returned, folder);
            let log = git_full(&folder, &["log", "--format=%s", "main"]);
            assert_eq!(log.matches('\n').count(), 1);
            let files = git_full(&folder, &["ls-files"]);
            assert_eq!(
                files.split_whitespace().collect::<Vec<_>>(),
                ["README", "a/x.py"]
            );
            assert_eq!(git_full(&folder, &["status", "--short"]), "");
            assert_eq!(
                fs::read_to_string(folder.join("a").join("x.py")).unwrap(),
                "one\n"
            );
            let error = project(task, &folder).await.unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        })
        .await;
}
