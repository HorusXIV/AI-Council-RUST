//! `ai-council` as a program: arguments, exit codes, output and what the commands store.

mod common;

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use ai_council::config::load;
use ai_council::db::Database;
use ai_council::models::{DataPolicy, JobState, TaskState as S};
use ai_council::orchestrator::office::{KILL, PAUSED};
use ai_council::orchestrator::providers::Providers;
use ai_council::orchestrator::pull_requests::Pulls;
use ai_council::orchestrator::store::{TaskFields, TaskStore};
use common::base;
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_ai-council");
static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Root {
    folder: TempDir,
    path: PathBuf,
    gitconfig: PathBuf,
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create folder");
    for entry in fs::read_dir(from).expect("read folder") {
        let entry = entry.expect("entry");
        let name = entry.file_name();
        if name == "local.toml" {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type().expect("file type").is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

impl Root {
    fn new() -> Self {
        let folder = tempfile::tempdir().expect("create root folder");
        let path = folder.path().join("root");
        let real = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for name in ["config", "agents"] {
            copy_folder(&real.join(name), &path.join(name));
        }
        let number = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let slice = format!("aictest{}-{number}.slice", std::process::id());
        fs::write(
            path.join("config/local.toml"),
            format!("slice = \"{slice}\"\n"),
        )
        .expect("write local config");
        let gitconfig = path.join("gitconfig");
        fs::write(
            &gitconfig,
            "[user]\n\tname = Lea\n\temail = lea@example.org\n",
        )
        .expect("write gitconfig");
        Root {
            folder,
            path,
            gitconfig,
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_with(
    root: &Root,
    args: &[String],
    envs: &[(&str, String)],
    stdin: Option<&str>,
) -> Run {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .env("AI_COUNCIL_ROOT", root.path())
        .env("GIT_CONFIG_GLOBAL", &root.gitconfig)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in envs {
        command.env(name, value);
    }
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().expect("start ai-council");
    if let Some(text) = stdin {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(text.as_bytes())
            .expect("write stdin");
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for ai-council");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn call_env(root: &Root, args: &[&str], envs: &[(&str, String)]) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let run = run_with(root, &args, envs, None);
    let normalized = run
        .stdout
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (run.code, normalized)
}

fn call(root: &Root, args: &[&str]) -> (i32, String) {
    call_env(root, args, &[])
}

fn call_raw(root: &Root, args: &[&str]) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let run = run_with(root, &args, &[], None);
    (run.code, run.stdout)
}

fn submit(root: &Root, source: &Path, more: &[&str]) -> (i32, String) {
    let source = source.to_str().expect("source path");
    let mut args: Vec<&str> = vec!["run", "--repo", source, "--submit-only"];
    args.extend_from_slice(more);
    call(root, &args)
}

fn submit_env(
    root: &Root,
    source: &Path,
    more: &[&str],
    envs: &[(&str, String)],
) -> (i32, String) {
    let source = source.to_str().expect("source path");
    let mut args: Vec<&str> = vec!["run", "--repo", source, "--submit-only"];
    args.extend_from_slice(more);
    call_env(root, &args, envs)
}

fn init_db(root: &Root) -> Rc<Database> {
    let (code, out) = call(root, &["init"]);
    assert_eq!(code, 0, "{out}");
    Rc::new(Database::open(&root.path().join("state/council.db")).expect("open database"))
}

fn source(tmp: &Path) -> PathBuf {
    base::init_repo(
        &tmp.join("source"),
        &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")],
    )
}

fn latest_job(db: &Rc<Database>) -> ai_council::models::Job {
    TaskStore::new(Rc::clone(db))
        .jobs()
        .expect("jobs")
        .into_iter()
        .max_by(|a, b| a.created_at.partial_cmp(&b.created_at).unwrap())
        .expect("a job")
}

#[test]
fn test_help_matches_captured_fixture() {
    let root = Root::new();
    let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cli");
    let root_help = fs::read_to_string(fixture_dir.join("root.txt")).expect("root help fixture");
    let commands: Vec<String> =
        serde_json::from_str(&fs::read_to_string(fixture_dir.join("commands.json")).unwrap())
            .expect("commands fixture");
    let help: HashMap<String, String> =
        serde_json::from_str(&fs::read_to_string(fixture_dir.join("help.json")).unwrap())
            .expect("help fixture");

    let run = run_with(&root, &["--help".to_string()], &[], None);
    assert_eq!(run.code, 0);
    assert_eq!(run.stdout, root_help);

    let listed: Vec<String> = root_help
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("    ")?;
            if rest.starts_with(' ') {
                return None;
            }
            let first = rest.split_whitespace().next()?;
            line[4..]
                .chars()
                .nth(first.len())
                .filter(|ch| *ch == ' ')
                .map(|_| first.to_string())
        })
        .collect();
    assert_eq!(listed, commands);

    for (key, expected) in &help {
        let args: Vec<String> = if key.is_empty() {
            vec!["--help".to_string()]
        } else if key.contains(' ') {
            let mut parts: Vec<String> = key.split(' ').map(str::to_string).collect();
            parts.push("--help".to_string());
            parts
        } else {
            vec![key.clone(), "--help".to_string()]
        };
        let run = run_with(&root, &args, &[], None);
        assert_eq!(run.code, 0, "{key}");
        assert_eq!(&run.stdout, expected, "help of {key:?}");
    }
}

#[test]
fn test_nobody_is_asked_whether_the_work_may_go_to_fhnw() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);

    let (code, _) = submit(&root, &source, &["--fhnw-ok", "Add a file"]);
    assert_eq!(code, 2);
    assert_eq!(submit(&root, &source, &["Add a file"]).0, 0);
    let local = root.path().join("config/local.toml");
    let text = fs::read_to_string(&local).unwrap();
    fs::write(&local, format!("fhnw_allowed = false\n{text}")).unwrap();
    assert_eq!(submit(&root, &source, &["Add another file"]).0, 0);
    let jobs = TaskStore::new(Rc::clone(&db)).jobs().unwrap();
    assert_eq!(
        jobs.iter().map(|job| job.fhnw_eligible).collect::<Vec<_>>(),
        vec![true, false]
    );
}

#[test]
fn test_submitting_a_single_task() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    let (code, text) = submit(
        &root,
        &source,
        &[
            "Add a file",
            "--data",
            "local_only",
            "--path",
            "src/**",
            "--check",
            "true",
            "--deadline",
            "2h",
            "--risk",
            "high",
        ],
    );
    assert_eq!(code, 0, "{text}");
    let store = TaskStore::new(Rc::clone(&db));
    let job = store.jobs().unwrap().remove(0);
    let task = store.tasks(None, &[]).unwrap().remove(0);
    assert!(text.contains(&job.id));
    assert_eq!(
        (job.project.as_str(), job.data_policy, job.fhnw_eligible),
        ("source", DataPolicy::LocalOnly, true)
    );
    assert_eq!(task.state, S::Ready);
    assert_eq!(task.contract.risk.as_str(), "high");
    assert_eq!(task.contract.permitted_paths, vec!["src/**".to_string()]);
    let deadline = task.contract.deadline.expect("deadline");
    assert!(deadline - job.created_at > 7100.0 && deadline - job.created_at <= 7201.0);
}

#[test]
fn test_no_external_provider_sees_a_job_that_did_not_allow_it() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    assert_eq!(submit(&root, &source, &["x"]).0, 0);
    let job = latest_job(&db);
    assert_eq!(job.data_policy, DataPolicy::Unset);
}

struct OnGithub {
    source: PathBuf,
    bin: PathBuf,
    asked: PathBuf,
    folder: PathBuf,
}

impl OnGithub {
    fn new(source: &Path, tmp: &Path) -> Self {
        let git = ["git", "-C", source.to_str().unwrap()];
        let status = Command::new(git[0])
            .args(&git[1..])
            .args(["remote", "add", "origin", "git@github.com:lea/shop.git"])
            .status()
            .unwrap();
        assert!(status.success());
        let bin = tmp.join("bin");
        fs::create_dir(&bin).unwrap();
        let asked = tmp.join("asked");
        let gh = OnGithub {
            source: source.to_path_buf(),
            bin,
            asked,
            folder: tmp.to_path_buf(),
        };
        gh.say(true, 0);
        gh
    }

    fn say(&self, push: bool, ahead: i64) {
        let program = self.bin.join("gh");
        let answer = format!(
            "{{\"permissions\": {{\"push\": {push}}}, \"ahead_by\": {ahead}}}"
        );
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> {}\necho '{}'\n",
            self.asked.display(),
            answer
        );
        fs::write(&program, script).unwrap();
        let mut permissions = fs::metadata(&program).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&program, permissions).unwrap();
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        let path = std::env::var("PATH").unwrap_or_default();
        vec![("PATH", format!("{}:{path}", self.bin.display()))]
    }

    fn path(&self) -> String {
        format!("{}:{}", self.bin.display(), std::env::var("PATH").unwrap_or_default())
    }
}

#[test]
fn test_github_only_for_projects_that_others_may_see() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    let gh = OnGithub::new(&source, tmp.path());
    let path = gh.path();
    let envs = [("PATH", path)];

    let last = |args: &[&str]| -> Result<(bool, bool, bool), String> {
        let (code, text) = submit_env(&root, &source, args, &envs);
        if code != 0 {
            return Err(text);
        }
        let job = latest_job(&db);
        let pull = Pulls::new(Rc::clone(&db)).get(&job.id).unwrap();
        Ok((job.github, job.copilot, pull.is_some()))
    };
    let nothing = (false, false, false);
    assert!(last(&["x", "--github", "--data", "local_only"])
        .unwrap_err()
        .contains("--data external_allowed"));
    assert!(last(&["x", "--copilot", "--data", "external_allowed"])
        .unwrap_err()
        .contains("needs --github"));
    assert_eq!(last(&["x", "--data", "external_allowed"]).unwrap(), nothing);
    assert_eq!(
        last(&["x", "--data", "external_allowed", "--github"]).unwrap(),
        (true, false, true)
    );
    assert_eq!(
        last(&["x", "--data", "external_allowed", "--github", "--copilot"]).unwrap(),
        (true, true, true)
    );
    assert_eq!(
        last(&["x", "--data", "external_allowed", "--github", "--research"]).unwrap(),
        (true, false, false)
    );
    let local = root.path().join("config/local.toml");
    let mut text = fs::read_to_string(&local).unwrap();
    text.push_str("[github]\nenabled = true\ncopilot = true\n");
    fs::write(&local, text).unwrap();
    assert_eq!(
        last(&["x", "--data", "external_allowed"]).unwrap(),
        (true, true, true)
    );
    assert_eq!(
        last(&["x", "--data", "external_allowed", "--no-copilot"]).unwrap(),
        (true, false, true)
    );
    assert_eq!(
        last(&["x", "--data", "external_allowed", "--no-github"]).unwrap(),
        nothing
    );
    assert_eq!(last(&["x", "--data", "local_only"]).unwrap(), nothing);
}

#[test]
fn test_problems_with_github_show_up_at_once() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    let gh = OnGithub::new(&source, tmp.path());
    let path = gh.path();
    let envs = [("PATH", path)];
    gh.say(false, 0);
    let (code, text) = submit_env(
        &root,
        &source,
        &["x", "--data", "external_allowed", "--github"],
        &envs,
    );
    assert_eq!(code, 1);
    assert!(text.contains("may not push to lea/shop"), "{text}");
    assert!(TaskStore::new(Rc::clone(&db)).jobs().unwrap().is_empty());
    gh.say(true, 1);
    let (code, text) = submit_env(
        &root,
        &source,
        &["x", "--data", "external_allowed", "--github"],
        &envs,
    );
    assert_eq!(code, 1);
    assert!(text.contains("not in main on GitHub yet"), "{text}");
    assert!(TaskStore::new(Rc::clone(&db)).jobs().unwrap().is_empty());
    let worktrees = root.path().join(".worktrees");
    let left = fs::read_dir(&worktrees).map(|entries| entries.count()).unwrap_or(0);
    assert_eq!(left, 0, "a clone without a job was left");
}

#[test]
fn test_what_was_cloned_is_what_has_to_be_on_github() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    let gh = OnGithub::new(&source, tmp.path());
    let sentinel = tmp.path().join("sentinel");
    let program = gh.bin.join("gh");
    let script = format!(
        "#!/bin/sh\n\
         echo \"$@\" >> {}\n\
         if [ ! -e {} ]; then\n\
           git -C {} -c user.name=u -c user.email=u@x commit -q --allow-empty -m mine\n\
           touch {}\n\
         fi\n\
         echo '{{\"permissions\": {{\"push\": true}}, \"ahead_by\": 0}}'\n",
        gh.asked.display(),
        sentinel.display(),
        source.display(),
        sentinel.display()
    );
    fs::write(&program, script).unwrap();
    let mut permissions = fs::metadata(&program).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&program, permissions).unwrap();
    let path = gh.path();
    let envs = [("PATH", path)];
    assert_eq!(
        submit_env(
            &root,
            &source,
            &["x", "--data", "external_allowed", "--github"],
            &envs
        )
        .0,
        0
    );
    let (job,) = {
        let jobs = TaskStore::new(Rc::clone(&db)).jobs().unwrap();
        assert_eq!(jobs.len(), 1);
        (jobs.into_iter().next().unwrap(),)
    };
    let mine = base::git(&source, &["rev-parse", "HEAD"]);
    assert_eq!(job.base_commit, mine);
    let asked = fs::read_to_string(&gh.asked).unwrap();
    assert!(
        asked.contains(&format!("compare/main...{}", job.base_commit)),
        "{asked}"
    );
}

#[test]
fn test_submitting_a_graph() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    let path = tmp.path().join("tasks.toml");
    fs::write(
        &path,
        r#"
[[tasks]]
key = "api"
contract = { objective = "Write the API", risk = "low" }
[[tasks]]
key = "docs"
depends_on = ["api"]
contract = { objective = "Describe it", kind = "document", role = "documentation_specialist" }
"#,
    )
    .unwrap();
    let path_text = path.to_str().unwrap();
    assert_eq!(submit(&root, &source, &["--tasks", path_text]).0, 0);
    let mut states: Vec<S> = TaskStore::new(Rc::clone(&db))
        .tasks(None, &[])
        .unwrap()
        .into_iter()
        .map(|task| task.state)
        .collect();
    states.sort_by_key(|state| state.as_str());
    let mut expected = vec![S::Ready, S::WaitingDependency];
    expected.sort_by_key(|state| state.as_str());
    assert_eq!(states, expected);
    assert_eq!(
        submit(&root, &source, &["--tasks", path_text, "and this"]).0,
        1
    );
    assert_eq!(
        submit(&root, &source, &["--tasks", path_text, "--type", "docs"]).0,
        1
    );
}

#[test]
fn test_bad_input_is_explained_and_stores_nothing() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    for args in [
        vec!["--deadline", "soon", "x"],
        vec![],
        vec!["--tasks", "/none.toml"],
        vec!["x", "--path", "../up"],
        vec!["x", "--path", "/etc/*"],
    ] {
        let (code, text) = submit(&root, &source, &args);
        assert_eq!(code, 1, "{args:?}: {text}");
        assert!(text.starts_with("Error: "), "{args:?}: {text}");
        assert!(TaskStore::new(Rc::clone(&db)).tasks(None, &[]).unwrap().is_empty());
    }
}

#[test]
fn test_not_a_repository() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let db = init_db(&root);
    let (code, text) = call(
        &root,
        &[
            "run",
            "--repo",
            tmp.path().to_str().unwrap(),
            "--submit-only",
            "x",
        ],
    );
    assert_eq!(code, 1);
    assert!(text.contains("not the root of a git repository"), "{text}");
    let _ = db;
}

#[test]
fn test_a_missing_program_is_named() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    let before = std::env::var("PATH").unwrap_or_default();
    let only_git = tmp.path().join("only-git");
    fs::create_dir(&only_git).unwrap();
    let path = only_git.to_str().unwrap().to_string();
    let envs = [("PATH", path)];
    for missing in ["git", "setpriv"] {
        let (code, out) = submit_env(&root, &source, &["Add a file"], &envs);
        assert_eq!(code, 1, "{missing}: {out}");
        assert!(out.contains(&format!("'{missing}'")), "{missing}: {out}");
        assert!(out.contains("could not be started"), "{missing}: {out}");
        assert!(!out.contains("Traceback"), "{missing}: {out}");
        assert!(TaskStore::new(Rc::clone(&db)).jobs().unwrap().is_empty());
        let real = before
            .split(':')
            .map(|folder| Path::new(folder).join(missing))
            .find(|candidate| candidate.exists())
            .expect("program before");
        symlink(real, only_git.join(missing)).unwrap();
    }
}

#[test]
fn test_pause_stop_resume() {
    let root = Root::new();
    let db = init_db(&root);
    assert_eq!(call(&root, &["pause"]).0, 0);
    assert!(db.flag(PAUSED).unwrap().is_some());
    assert_eq!(call(&root, &["stop"]).0, 0);
    assert!(db.flag(KILL).unwrap().is_some());
    assert_eq!(call(&root, &["resume"]).0, 0);
    assert_eq!((db.flag(PAUSED).unwrap(), db.flag(KILL).unwrap()), (None, None));
    assert_eq!(call(&root, &["pause", "planet-express"]).0, 0);
    assert!(!Providers::new(Rc::clone(&db)).status("planet-express").unwrap().available());
    assert_eq!(call(&root, &["resume", "planet-express"]).0, 0);
    assert!(Providers::new(Rc::clone(&db)).status("planet-express").unwrap().available());
    assert_eq!(call(&root, &["pause", "nobody"]).0, 1);
}

#[test]
fn test_stopped_office_does_not_start_work() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    call(&root, &["stop"]);
    let (code, text) = call(
        &root,
        &["run", "--repo", source.to_str().unwrap(), "x"],
    );
    assert_eq!(code, 1);
    assert!(text.contains("resume"), "{text}");
    let _ = db;
}

#[test]
fn test_decisions_of_a_person() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    submit(&root, &source, &["x"]);
    let store = TaskStore::new(Rc::clone(&db));
    let task = store.tasks(None, &[]).unwrap().remove(0).id;
    assert_eq!(call(&root, &["approve", &task]).0, 1);
    store
        .transition(
            &task,
            S::NeedsHelp,
            "stuck",
            TaskFields {
                attempts: Some(3),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(call(&root, &["retry", &task]).0, 0);
    assert_eq!(
        (store.get(&task).unwrap().state, store.get(&task).unwrap().attempts),
        (S::Ready, 0)
    );
    store
        .transition(&task, S::NeedsApproval, "", TaskFields::default())
        .unwrap();
    assert_eq!(call(&root, &["approve", &task]).0, 0);
    assert_eq!(db.flag(&format!("approval:{task}")).unwrap().as_deref(), Some("approve"));
    let job = store.jobs().unwrap().remove(0);
    assert_eq!(call(&root, &["cancel", &job.id]).0, 0);
    assert_eq!(store.get(&task).unwrap().state, S::Cancelled);
    assert_eq!(call(&root, &["cancel", "t-none"]).0, 1);
}

#[test]
fn test_writing_to_an_agent() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    submit(&root, &source, &["x"]);
    let task = TaskStore::new(Rc::clone(&db))
        .tasks(None, &[])
        .unwrap()
        .remove(0)
        .id;
    assert_eq!(
        call(
            &root,
            &["msg", "send", "--to", "ada", "--task", &task, "Use tabs"]
        )
        .0,
        0
    );
    assert_eq!(
        call(&root, &["msg", "send", "--to", "nobody", "--task", &task, "hi"]).0,
        1
    );
    let rows = db.all("SELECT * FROM messages", &[]).unwrap();
    let senders: Vec<String> = rows.iter().map(|row| row.get("sender")).collect();
    assert_eq!(senders, vec!["human".to_string()]);
}

#[test]
fn test_shipped_configuration_is_careful() {
    let root = Root::new();
    let settings = load(Some(root.path())).expect("load configuration");
    assert_eq!(settings.concurrency.requests, 8);
    assert!(settings.staff().contains("ben-7"));
    assert!(!settings.staff().contains("claude-2"));
    assert!(
        settings.agents.values().filter(|agent| !agent.elastic).count() >= 4
    );
    let key = settings
        .providers
        .get("planet-express")
        .and_then(|provider| provider.api_key_file.as_deref())
        .expect("api key file");
    assert!(Path::new(key).file_name().unwrap().to_string_lossy().ends_with(".key"));
}

#[test]
fn test_the_mode_of_a_job() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    let last = |args: &[&str]| -> String {
        let mut all = vec!["x"];
        all.extend_from_slice(args);
        let (code, text) = submit(&root, &source, &all);
        if code != 0 {
            return text;
        }
        latest_job(&db).mode
    };
    assert_eq!(
        (last(&[]), last(&["--mode", "quality"])),
        ("automatic".to_string(), "quality".to_string())
    );
    assert!(last(&["--mode", "cheap"])
        .contains("there are only automatic, economy, balanced, quality"));
    let local = root.path().join("config/local.toml");
    let text = fs::read_to_string(&local).unwrap();
    fs::write(&local, format!("mode = \"economy\"\n{text}")).unwrap();
    assert_eq!(last(&[]), "economy");
    let text = fs::read_to_string(&local).unwrap();
    fs::write(&local, text.replace("economy", "cheap")).unwrap();
    assert!(last(&[]).contains("'cheap' is not one of"));
}

#[test]
fn test_whether_an_architect_plans_first() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    for (args, kind) in [
        (vec!["Write a parser"], "plan"),
        (vec!["Write a parser", "--no-plan"], "implement"),
        (vec!["Write a parser", "--research"], "research"),
        (vec!["Write a parser", "--mode", "balanced"], "implement"),
        (
            vec!["Write a parser", "--mode", "balanced", "--plan"],
            "plan",
        ),
    ] {
        assert_eq!(submit(&root, &source, &args).0, 0, "{args:?}");
        let job = latest_job(&db);
        let tasks = TaskStore::new(Rc::clone(&db))
            .tasks(Some(&job.id), &[])
            .unwrap();
        let kinds: Vec<&str> = tasks.iter().map(|task| task.contract.kind.as_str()).collect();
        assert_eq!(kinds, vec![kind], "{args:?}");
    }
}

#[test]
fn test_the_morning_report() {
    let root = Root::new();
    let tmp = tempfile::tempdir().unwrap();
    let source = source(tmp.path());
    let db = init_db(&root);
    submit(&root, &source, &["Write a parser", "--path", "src/**"]);
    let store = TaskStore::new(Rc::clone(&db));
    let tasks = store.tasks(None, &[]).unwrap();
    assert_eq!(tasks.len(), 1);
    let task = &tasks[0];
    store
        .transition(task.id.as_str(), S::NeedsHelp, "it is stuck", TaskFields::default())
        .unwrap();
    let (code, out) = call(&root, &["report"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("## Needs you - “Write a parser”: it is stuck: `ai-council retry"),
        "{out}"
    );
    assert!(out.contains("## Write a parser"), "{out}");
    let connection = rusqlite::Connection::open(&db.path).unwrap();
    connection
        .execute("UPDATE jobs SET state = 'CANCELLED'", [])
        .unwrap();
    connection
        .execute("UPDATE events SET at = at - 7200", [])
        .unwrap();
    let (_, out) = call(&root, &["report", "--since", "1h"]);
    assert!(!out.contains("## Write a parser"), "{out}");
    let (_, out) = call(&root, &["report", "--since", "3h"]);
    assert!(out.contains("## Write a parser"), "{out}");
    assert_eq!(call(&root, &["report", "--since", "yesterday"]).0, 1);
    let _ = &root.folder;
    let _ = &root;
    let _ = &gh_unused();
}

fn gh_unused() {}
