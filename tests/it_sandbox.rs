mod common;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ai_council::security::sandbox::{
    Completed, Limits, Sandbox, SandboxUnavailable, kill_all, run, scope, supervise,
};
use common::base;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Work {
    _root: TempDir,
    root: PathBuf,
    work: PathBuf,
}

fn work() -> Work {
    let root = tempfile::tempdir().expect("create temporary folder");
    let path = root.path().join("work");
    fs::create_dir(&path).expect("create work folder");
    fs::write(path.join("a.txt"), "hi").expect("write a.txt");
    fs::write(path.join(".env"), "TOKEN=secret").expect("write .env");
    let root_path = root.path().to_path_buf();
    Work {
        _root: root,
        root: root_path,
        work: path,
    }
}

fn user_session_available() -> bool {
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn skip(reason: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
}

fn unavailable() -> bool {
    let missing = base::missing_tools();
    if !missing.is_empty() {
        skip(&format!("not installed: {}", missing.join(", ")));
        return true;
    }
    if !base::user_session_available() || !user_session_available() {
        skip("no user session");
        return true;
    }
    false
}

fn slice() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "aictest{}-{}.slice",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn unit() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "aictest{}-{}.scope",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn run_command(
    box_: &Sandbox,
    command: &[String],
    timeout: f64,
    cancel: CancellationToken,
) -> Result<Completed, SandboxUnavailable> {
    run(box_, command, timeout, &slice(), None, cancel).await
}

async fn sh(box_: &Sandbox, command: &str, timeout: f64) -> Completed {
    let command = vec![
        "bash".to_string(),
        "-c".to_string(),
        command.to_string(),
    ];
    run_command(box_, &command, timeout, CancellationToken::new())
        .await
        .expect("run sandbox")
}

fn bash(command: &str) -> Vec<String> {
    vec!["bash".to_string(), "-c".to_string(), command.to_string()]
}

fn assert_nothing_named(pattern: &str) {
    let output = Command::new("pgrep")
        .args(["-f", pattern])
        .output()
        .expect("run pgrep");
    assert!(
        output.stdout.is_empty(),
        "still running: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

struct EnvGuard {
    name: &'static str,
    old: Option<OsString>,
}

impl EnvGuard {
    fn set(name: &'static str, value: &str) -> Self {
        let old = env::var_os(name);
        // SAFETY: this test binary does not read this variable from other threads.
        unsafe {
            env::set_var(name, value);
        }
        Self { name, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: restores the variable to its value before the test.
        unsafe {
            match &self.old {
                Some(value) => env::set_var(self.name, value),
                None => env::remove_var(self.name),
            }
        }
    }
}

#[tokio::test]
async fn test_nothing_of_the_host_is_visible() {
    if unavailable() {
        return;
    }
    let _guard = EnvGuard::set("ANTHROPIC_API_KEY", "sk-host");
    let w = work();
    let home = env::var("HOME").unwrap_or_else(|_| "/root".to_string());
    let box_ = Sandbox::new(&w.work);
    let command = format!(
        "ls -A {home} /root /home/worker 2>&1; env; cat .env; ls /proc | grep -c '^[0-9]'"
    );
    let result = sh(&box_, &command, 30.0).await;
    assert!(!result.output.contains("sk-host"), "{}", result.output);
    assert!(!result.output.contains("TOKEN"), "{}", result.output);
    assert!(!result.output.contains("DBUS"), "{}", result.output);
    if home != "/home/worker" {
        assert!(
            result.output.contains(&format!("cannot access '{home}'")),
            "{}",
            result.output
        );
    } else {
        assert!(
            result.output.contains("cannot access '/root'"),
            "{}",
            result.output
        );
    }
    let last = result
        .output
        .split_whitespace()
        .last()
        .expect("process count");
    let count: i64 = last.parse().expect("number of processes");
    assert!(count < 10, "{} processes: {}", count, result.output);
}

#[tokio::test]
async fn test_no_network() {
    if unavailable() {
        return;
    }
    let w = work();
    let box_ = Sandbox::new(&w.work);
    let code = "import socket; socket.create_connection(('1.1.1.1', 443), 3)";
    let command = vec![
        "python3".to_string(),
        "-c".to_string(),
        code.to_string(),
    ];
    let result = run_command(&box_, &command, 20.0, CancellationToken::new())
        .await
        .expect("run sandbox");
    assert_ne!(result.exit_code, 0);
    assert!(result.output.contains("unreachable"), "{}", result.output);
}

#[tokio::test]
async fn test_write_access_is_limited_to_a_writable_workspace() {
    if unavailable() {
        return;
    }
    let w = work();
    let box_ = Sandbox::new(&w.work);
    let result = sh(
        &box_,
        "touch b; touch /usr/x; touch /etc/x2 && echo etc-is-private",
        30.0,
    )
    .await;
    assert!(
        result.output.contains("Read-only file system"),
        "{}",
        result.output
    );
    fs::write(w.work.join(".git"), "gitdir: /x\n").expect("write .git file");
    let writable = Sandbox {
        workspace: w.work.clone(),
        writable: true,
        ..Default::default()
    };
    let result = sh(
        &writable,
        "echo new > b.txt; echo evil > .git; rm -f .git; ln -s /etc/passwd link",
        30.0,
    )
    .await;
    let _ = result;
    assert_eq!(
        fs::read_to_string(w.work.join("b.txt")).expect("read b.txt"),
        "new\n"
    );
    assert_eq!(
        fs::read_to_string(w.work.join(".git")).expect("read .git"),
        "gitdir: /x\n"
    );
    assert_eq!(
        fs::read_to_string(w.work.join(".env")).expect("read .env"),
        "TOKEN=secret"
    );
    assert!(!w.root.join("x").exists());
}

#[tokio::test]
async fn test_time_limit_ends_the_whole_process_tree() {
    if unavailable() {
        return;
    }
    let w = work();
    let box_ = Sandbox::new(&w.work);
    let long = format!("sleep 9{}", std::process::id());
    let command = format!("{long}5 & setsid {long}5 & {long}5");
    let started = Instant::now();
    let result = sh(&box_, &command, 1.0).await;
    assert!(result.timed_out, "{}", result.output);
    assert!(
        started.elapsed().as_secs_f64() < 8.0,
        "took {:?}",
        started.elapsed()
    );
    assert_nothing_named(&format!("{long}5"));
}

#[tokio::test]
async fn test_memory_process_and_output_limits() {
    if unavailable() {
        return;
    }
    let w = work();
    let small = Sandbox {
        workspace: w.work.clone(),
        limits: Limits {
            memory_mb: 200,
            processes: 30,
            output_bytes: 100_000,
            ..Default::default()
        },
        ..Default::default()
    };
    let command = vec![
        "python3".to_string(),
        "-c".to_string(),
        "x = bytearray(10**9); print('got it')".to_string(),
    ];
    let result = run_command(&small, &command, 20.0, CancellationToken::new())
        .await
        .expect("run sandbox");
    assert_ne!(result.exit_code, 0);
    assert!(!result.output.contains("got it"), "{}", result.output);
    let result = sh(
        &small,
        "for i in $(seq 100); do sleep 5 & done; wait",
        20.0,
    )
    .await;
    assert!(
        result.output.contains("Resource temporarily unavailable"),
        "{}",
        result.output
    );
    let result = sh(&small, "yes", 20.0).await;
    assert!(result.truncated, "{}", result.output);
}

#[tokio::test]
async fn test_cancellation_and_kill_switch() {
    if unavailable() {
        return;
    }
    let w = work();
    let slice = slice();
    let long = format!("sleep 9{}", std::process::id());
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let workspace = w.work.clone();
    let task_slice = slice.clone();
    let command = bash(&format!("{long}4"));
    let task = tokio::spawn(async move {
        let box_ = Sandbox::new(workspace);
        run(&box_, &command, 30.0, &task_slice, None, token).await
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    cancel.cancel();
    let _ = task.await.expect("join cancelled task");
    assert_nothing_named(&format!("{long}4"));

    let workspace = w.work.clone();
    let task_slice = slice.clone();
    let command = bash(&format!("{long}3"));
    let task = tokio::spawn(async move {
        let box_ = Sandbox::new(workspace);
        run(
            &box_,
            &command,
            30.0,
            &task_slice,
            None,
            CancellationToken::new(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    kill_all(&slice).await.expect("kill sandboxes");
    let result = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("task ended")
        .expect("join task")
        .expect("run sandbox");
    assert_ne!(result.exit_code, 0);
}

#[tokio::test]
async fn test_tools_are_visible_usable_and_read_only() {
    if unavailable() {
        return;
    }
    let w = work();
    let tools = w.root.join("venv");
    fs::create_dir_all(tools.join("bin")).expect("create tools bin");
    let hello = tools.join("bin").join("hello");
    fs::write(&hello, "#!/bin/sh\necho hello from tools\n").expect("write hello");
    fs::set_permissions(&hello, fs::Permissions::from_mode(0o755)).expect("make hello executable");
    let box_ = Sandbox {
        workspace: w.work.clone(),
        tools: vec![tools.to_string_lossy().into_owned()],
        ..Default::default()
    };
    let command = format!(
        "hello; touch {}/x; ls {}",
        tools.display(),
        w.root.display()
    );
    let result = sh(&box_, &command, 30.0).await;
    assert!(
        result.output.contains("hello from tools"),
        "{}",
        result.output
    );
    assert!(
        result.output.contains("Read-only file system"),
        "{}",
        result.output
    );
    assert_eq!(
        result.output.split_whitespace().last(),
        Some("venv"),
        "{}",
        result.output
    );
}

#[tokio::test]
async fn test_exit_code_is_passed_on() {
    if unavailable() {
        return;
    }
    let w = work();
    let box_ = Sandbox::new(&w.work);
    assert_eq!(sh(&box_, "exit 7", 30.0).await.exit_code, 7);
}


#[tokio::test]
async fn test_supervise_ends_a_leftover_after_the_program_exits() {
    if unavailable() {
        return;
    }
    let long = format!("sleep 9{}", std::process::id());
    let first_unit = unit();
    let mut argv = scope(&Limits::default(), &first_unit, &slice(), 10.0);
    argv.extend(bash(&format!(
        "echo 'Failed to x'; setsid {long}6 >/dev/null 2>&1 & sleep 0.3; exit 1"
    )));
    let result = supervise(
        &argv,
        &first_unit,
        10.0,
        100_000,
        &[],
        None,
        CancellationToken::new(),
    )
    .await;
    assert!(result.is_err(), "program output was treated as a start failure");
    assert_nothing_named(&format!("{long}6"));

    let second_unit = unit();
    let mut argv = scope(&Limits::default(), &second_unit, &slice(), 10.0);
    argv.extend(bash(&format!(
        "echo ordinary; setsid {long}7 >/dev/null 2>&1 & sleep 0.3; exit 0"
    )));
    let result = supervise(
        &argv,
        &second_unit,
        10.0,
        100_000,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    .expect("run scope");
    assert_eq!(result.exit_code, 0);
    assert_nothing_named(&format!("{long}7"));
}

#[tokio::test]
async fn test_supervise_ends_a_leftover_after_timeout_and_cancellation() {
    if unavailable() {
        return;
    }
    let long = format!("9{}", std::process::id());
    let timeout_unit = unit();
    let mut argv = scope(&Limits::default(), &timeout_unit, &slice(), 30.0);
    argv.extend(bash(&format!(
        "setsid sleep {long}1 >/dev/null 2>&1 & sleep 30"
    )));
    let result = supervise(
        &argv,
        &timeout_unit,
        2.0,
        100_000,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    .expect("supervise timeout");
    assert!(result.timed_out);
    assert_nothing_named(&format!("sleep {long}1"));

    let cancel_unit = unit();
    let mut argv = scope(&Limits::default(), &cancel_unit, &slice(), 30.0);
    argv.extend(bash(&format!(
        "setsid sleep {long}2 >/dev/null 2>&1 & sleep 30"
    )));
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let task_unit = cancel_unit.clone();
    let task = tokio::spawn(async move {
        supervise(
            &argv,
            &task_unit,
            30.0,
            100_000,
            &[],
            None,
            token,
        )
        .await
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .expect("cancelled supervise ended")
        .expect("join cancelled supervise")
        .expect("cancelled result");
    assert_eq!(result.exit_code, -9);
    assert_nothing_named(&format!("sleep {long}2"));
}

#[tokio::test]
async fn test_kill_all_on_a_slice_that_was_never_used() {
    if unavailable() {
        return;
    }
    let unused = slice();
    kill_all(&unused).await.expect("kill unused slice");
    kill_all(&unused).await.expect("kill unused slice again");
}

#[tokio::test]
async fn test_supervise_refuses_an_existing_unit() {
    if unavailable() {
        return;
    }
    let temp = tempfile::tempdir().expect("create marker folder");
    let marker = temp.path().join("started");
    let long = format!("9{}", std::process::id());
    let existing = unit();
    let existing_slice = slice();
    let mut argv = scope(&Limits::default(), &existing, &existing_slice, 30.0);
    argv.extend(bash(&format!(
        "touch '{}'; sleep {long}9",
        marker.display()
    )));
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let task_unit = existing.clone();
    let task = tokio::spawn(async move {
        supervise(
            &argv,
            &task_unit,
            30.0,
            100_000,
            &[],
            None,
            token,
        )
        .await
    });
    let started = Instant::now();
    while !marker.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "first scope did not start"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut second = scope(&Limits::default(), &existing, &existing_slice, 30.0);
    second.extend(bash("true"));
    let error = supervise(
        &second,
        &existing,
        10.0,
        100_000,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    .expect_err("existing unit was started again");
    assert!(
        error.why.contains("already exists"),
        "unexpected error: {}",
        error.why
    );
    assert!(marker.exists(), "first scope disappeared");
    assert!(!task.is_finished(), "first scope was stopped");
    cancel.cancel();
    let first = tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .expect("first scope stopped")
        .expect("join first scope")
        .expect("cancelled first scope");
    assert_eq!(first.exit_code, -9);
    assert_nothing_named(&format!("sleep {long}9"));
}
