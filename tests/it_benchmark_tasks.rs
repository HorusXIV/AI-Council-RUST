//! Every benchmark task can be solved, and its hidden tests notice when it is not.

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use ai_council::config::project_root;

const KINDS: &[&str] = &["feature", "fix", "refactor", "tests", "performance", "security"];
const FIELDS: &[&str] = &[
    "title",
    "kind",
    "difficulty",
    "objective",
    "specification",
    "paths",
    "check",
];
const FIELDS_TEXT: &str = "check, difficulty, kind, objective, paths, specification, title";
const TASKS_ENV: &str = "CHECK_BENCHMARK_TASKS";

fn skip(reason: &str) {
    eprintln!("skipped: {reason}");
}

fn python_with_pytest() -> Option<String> {
    for program in ["python", "python3"] {
        let Some(path) = common_which(program) else {
            continue;
        };
        let works = Command::new(&path)
            .args(["-m", "pytest", "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if works {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

fn common_which(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = env::var_os("PATH")?;
    for folder in env::split_paths(&path) {
        let candidate = if folder.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            folder.join(program)
        };
        if fs::metadata(&candidate)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

fn tail_chars(text: &str, count: usize) -> String {
    let length = text.chars().count();
    if length <= count {
        text.to_string()
    } else {
        text.chars().skip(length - count).collect()
    }
}

fn copy_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let meta = fs::metadata(&from)?;
        if meta.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn passes(command: &[String], folder: &Path) -> (bool, String) {
    if command.is_empty() {
        return (false, String::new());
    }
    let mut process = Command::new(&command[0]);
    process.args(&command[1..]);
    process.env_clear();
    process.env("PATH", env::var_os("PATH").unwrap_or_default());
    process.env("PYTHONPATH", folder);
    process.env("PYTHONDONTWRITEBYTECODE", "1");
    process.env("LANG", "C.UTF-8");
    process.current_dir(folder);
    process.stdin(Stdio::null());
    process.stdout(Stdio::piped());
    process.stderr(Stdio::piped());
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => return (false, error.to_string()),
    };
    let mut stdout = child.stdout.take().expect("stdout pipe");
    let mut stderr = child.stderr.take().expect("stderr pipe");
    let out_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        buffer
    });
    let err_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        buffer
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return (false, "it took longer than 60 seconds".to_string());
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return (false, error.to_string());
            }
        }
    };
    let out = out_reader.join().unwrap_or_default();
    let err = err_reader.join().unwrap_or_default();
    let mut output = String::from_utf8_lossy(&out).into_owned();
    output.push_str(&String::from_utf8_lossy(&err));
    (
        status.success(),
        tail_chars(&output, 1500),
    )
}

fn good_fnmatch(path: &str, pattern: &str) -> bool {
    glob::Pattern::new(pattern)
        .map(|found| found.matches(path))
        .unwrap_or(false)
}

fn solution_files(root: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => solution_files(&path, found),
            Ok(meta) if meta.is_file() => found.push(path),
            _ => {}
        }
    }
}

fn problems(task: &Path, python: &str) -> Vec<String> {
    let text = match fs::read_to_string(task.join("task.toml")) {
        Ok(text) => text,
        Err(error) => return vec![format!("task.toml: {error}")],
    };
    let value: toml::Value = match toml::from_str(&text) {
        Ok(value) => value,
        Err(error) => return vec![format!("task.toml: {error}")],
    };
    let Some(about) = value.as_table() else {
        return vec![format!(
            "task.toml needs exactly these fields: {FIELDS_TEXT}"
        )];
    };
    if about.len() != FIELDS.len() || FIELDS.iter().any(|field| !about.contains_key(*field)) {
        return vec![format!(
            "task.toml needs exactly these fields: {FIELDS_TEXT}"
        )];
    }
    let mut found = Vec::new();
    let kind = about.get("kind").and_then(toml::Value::as_str);
    let difficulty = about.get("difficulty").and_then(toml::Value::as_str);
    if !kind.is_some_and(|kind| KINDS.contains(&kind))
        || !difficulty.is_some_and(|value| matches!(value, "easy" | "medium" | "hard"))
    {
        found.push("unknown kind or difficulty".to_string());
    }
    let objective = about
        .get("objective")
        .and_then(toml::Value::as_str)
        .unwrap_or("");
    let specification = about
        .get("specification")
        .and_then(toml::Value::as_str)
        .unwrap_or("");
    if format!("{objective}{specification}")
        .to_lowercase()
        .contains("hidden")
    {
        found.push("the text must not mention the hidden tests".to_string());
    }
    let patterns: Vec<&str> = about
        .get("paths")
        .and_then(toml::Value::as_array)
        .map(|paths| paths.iter().filter_map(toml::Value::as_str).collect())
        .unwrap_or_default();
    let solution_root = task.join("solution");
    let mut solution = Vec::new();
    solution_files(&solution_root, &mut solution);
    if solution.is_empty() {
        found.push("there is no solution".to_string());
    }
    for file in &solution {
        let relative = file
            .strip_prefix(&solution_root)
            .unwrap_or(file)
            .to_string_lossy()
            .into_owned();
        if !patterns
            .iter()
            .any(|pattern| good_fnmatch(&relative, pattern))
        {
            found.push(format!(
                "the solution changes {relative}, which is not in `paths`"
            ));
        }
    }
    if let Ok(entries) = fs::read_dir(task.join("hidden")) {
        if entries.flatten().any(|entry| {
            task.join("repo")
                .join(entry.file_name())
                .exists()
        }) {
            found.push("a hidden test has the name of a file in repo/".to_string());
        }
    }

    let Ok(folder) = tempfile::tempdir() else {
        found.push("could not make a temporary folder".to_string());
        return found;
    };
    let before = folder.path().join("before");
    let after = folder.path().join("after");
    for tree in [&before, &after] {
        if let Err(error) = copy_tree(&task.join("repo"), tree) {
            found.push(format!("could not copy repo: {error}"));
            return found;
        }
    }
    if let Err(error) = copy_tree(&task.join("solution"), &after) {
        found.push(format!("could not copy solution: {error}"));
        return found;
    }
    let check_text = about
        .get("check")
        .and_then(toml::Value::as_str)
        .unwrap_or("");
    let check: Vec<String> = check_text
        .split_whitespace()
        .map(|part| {
            if part == "python" {
                python.to_string()
            } else {
                part.to_string()
            }
        })
        .collect();
    let (good, output) = passes(&check, &after);
    if !good {
        found.push(format!(
            "`{check_text}` fails with the solution:\n{output}"
        ));
    }
    for tree in [&before, &after] {
        if let Err(error) = copy_tree(&task.join("hidden"), &tree.join("hidden_tests")) {
            found.push(format!("could not copy hidden tests: {error}"));
            return found;
        }
    }
    let tests = vec![
        python.to_string(),
        "-m".to_string(),
        "pytest".to_string(),
        "-q".to_string(),
        "-p".to_string(),
        "no:cacheprovider".to_string(),
        "--rootdir=.".to_string(),
        "hidden_tests".to_string(),
    ];
    if passes(&tests, &before).0 {
        found.push("the hidden tests pass without the solution".to_string());
    }
    let (good, output) = passes(&tests, &after);
    if !good {
        found.push(format!("the hidden tests fail with the solution:\n{output}"));
    }
    found
}

fn check_tasks(python: &str) -> bool {
    let tasks_root = project_root().join("benchmark").join("tasks");
    let requested = env::var(TASKS_ENV).unwrap_or_default();
    let names: Vec<String> = requested
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let tasks: Vec<PathBuf> = if names.is_empty() {
        let mut found: Vec<PathBuf> = fs::read_dir(&tasks_root)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        found.sort_by_key(|path| path.file_name().map(|name| name.to_os_string()));
        found
    } else {
        names
            .iter()
            .map(|name| tasks_root.join(name))
            .collect()
    };

    let results: Mutex<Vec<Option<Vec<String>>>> =
        Mutex::new((0..tasks.len()).map(|_| None).collect());
    let next = AtomicUsize::new(0);
    let workers = tasks.len().min(8);
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= tasks.len() {
                    break;
                }
                let found = problems(&tasks[index], python);
                results.lock().unwrap()[index] = Some(found);
            });
        }
    });

    let mut bad = false;
    let results = results.into_inner().unwrap();
    for (task, found) in tasks.iter().zip(results) {
        let name = task
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| task.display().to_string());
        let found = found.unwrap_or_default();
        if found.is_empty() {
            println!("ok  {name}");
        } else {
            bad = true;
            println!("BAD {name}");
            for problem in found {
                println!("    {problem}");
            }
        }
    }
    bad
}

#[test]
fn test_benchmark_tasks() {
    let tasks_root = project_root().join("benchmark").join("tasks");
    if !tasks_root.is_dir() {
        skip("no benchmark tasks");
        return;
    }
    let Some(python) = python_with_pytest() else {
        if common_which("python").is_some() || common_which("python3").is_some() {
            skip("pytest is not installed");
        } else {
            skip("Python is not installed");
        }
        return;
    };
    assert!(!check_tasks(&python), "some benchmark tasks are broken");
}
