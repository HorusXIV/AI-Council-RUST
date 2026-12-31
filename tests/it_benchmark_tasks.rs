mod common;

use std::process::{Command, Stdio};

use ai_council::config::project_root;

fn skip(reason: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
}

fn pytest_available() -> bool {
    for program in ["python", "python3"] {
        let works = Command::new(program)
            .args(["-m", "pytest", "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if works {
            return true;
        }
    }
    false
}

#[test]
fn test_benchmark_tasks() {
    let root = project_root();
    let tasks = root.join("benchmark").join("tasks");
    if !tasks.is_dir() {
        skip("no benchmark tasks");
        return;
    }
    if !pytest_available() {
        skip("pytest is not installed");
        return;
    }
    let script = root.join("scripts").join("check_benchmark.sh");
    let done = Command::new(&script)
        .output()
        .expect("run check_benchmark.sh");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}
