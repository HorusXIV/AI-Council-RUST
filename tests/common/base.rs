use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

/// The slice an office stops when it starts; keeps leftover scopes of one test run apart.
pub fn slice() -> String {
    format!("aictest{}.slice", std::process::id())
}

/// Put together here, so that this file itself can be shown to everybody.
pub const KEY: &str = concat!("AKIA", "ABCDEFGH", "ABCDEFGH");

pub const PRIVATE: (&str, &str) = (
    concat!("-----BEGIN ", "PRIVATE ", "KEY-----"),
    concat!("-----END ", "PRIVATE ", "KEY-----"),
);

/// What git takes the person for, whoever runs the tests.
pub fn write_gitconfig(folder: &Path) -> PathBuf {
    let path = folder.join("gitconfig");
    fs::write(&path, "[user]\n\tname = Lea\n\temail = lea@example.org\n").expect("write gitconfig");
    path
}

/// Writes a gitconfig for the test person and points `GIT_CONFIG_GLOBAL` at it.
pub fn use_test_person(folder: &Path) -> PathBuf {
    let path = write_gitconfig(folder);
    // SAFETY: meant to be called once before tests spawn git; tests that use it
    // run in a fresh test binary.
    unsafe {
        env::set_var("GIT_CONFIG_GLOBAL", &path);
    }
    path
}

pub fn which(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for folder in env::split_paths(&path) {
        let candidate = if folder.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            folder.join(program)
        };
        if executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn find_opencode() -> Option<PathBuf> {
    let found = which("opencode").or_else(|| {
        let home = env::var_os("HOME").map(PathBuf::from)?;
        Some(home.join(".opencode").join("bin").join("opencode"))
    })?;
    let path = found.canonicalize().unwrap_or(found);
    path.is_file().then_some(path)
}

pub fn missing_tools() -> Vec<&'static str> {
    ["bwrap", "systemd-run", "prlimit", "setpriv", "openssl"]
        .into_iter()
        .filter(|tool| which(tool).is_none())
        .collect()
}

pub fn user_session_available() -> bool {
    env::var_os("XDG_RUNTIME_DIR").is_some()
}

pub fn sandbox_available() -> bool {
    missing_tools().is_empty() && user_session_available()
}

pub fn opencode_available() -> bool {
    find_opencode().is_some() && sandbox_available()
}

pub fn documents_available() -> bool {
    sandbox_available() && which("pdftotext").is_some()
}

pub fn git_output(folder: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(folder)
        .output()
        .expect("run git")
}

pub fn git(folder: &Path, args: &[&str]) -> String {
    let output = git_output(folder, args);
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Runs `git init -qb main`, adds the files and makes the first commit.
pub fn init_repo(folder: &Path, files: &[(&str, &str)]) -> PathBuf {
    fs::create_dir_all(folder).expect("create repository folder");
    for (name, text) in files {
        let path = folder.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent folder");
        }
        fs::write(path, text).expect("write repository file");
    }
    git(folder, &["init", "-qb", "main"]);
    git(folder, &["add", "-A"]);
    git(
        folder,
        &[
            "-c",
            "user.name=u",
            "-c",
            "user.email=u@x",
            "commit",
            "-qm",
            "1",
            "--allow-empty",
        ],
    );
    folder.to_path_buf()
}

pub fn temp_repo(files: &[(&str, &str)]) -> TempDir {
    let folder = tempfile::tempdir().expect("create temporary folder");
    init_repo(folder.path(), files);
    folder
}

/// The source repository used by office tests: `app.py` and `AGENTS.md`.
pub fn source_repo(parent: &Path) -> PathBuf {
    let folder = parent.join("source");
    init_repo(&folder, &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")])
}
