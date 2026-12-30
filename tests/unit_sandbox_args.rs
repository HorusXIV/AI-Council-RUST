use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use ai_council::config::OrderedMap;
use ai_council::security::sandbox::{Limits, Sandbox, command_line, supervise};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct Fixture {
    name: String,
    input: Input,
    expected_argv: Vec<String>,
}

#[derive(Deserialize)]
struct Input {
    setup: Setup,
    sandbox: SandboxInput,
    command: Vec<String>,
    unit: String,
    slice: String,
    timeout: f64,
}

#[derive(Deserialize)]
struct Setup {
    #[serde(default)]
    dirs: Vec<String>,
    #[serde(default)]
    files: Vec<(String, String)>,
    #[serde(default)]
    symlinks: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct SandboxInput {
    workspace: String,
    writable: bool,
    home: Option<String>,
    git_dir: Option<String>,
    readonly: Vec<(String, String)>,
    sockets: Vec<(String, String)>,
    tools: Vec<String>,
    env: Vec<(String, String)>,
    masked: Vec<String>,
    proxy: Option<(u16, String)>,
    packages: Option<String>,
    layers: Vec<(String, String)>,
    limits: Limits,
}

fn expand(text: &str, root: &Path, files: &Path) -> String {
    text.replace("{TMP}", &root.to_string_lossy())
        .replace("{FILES}", &files.to_string_lossy())
}

fn expand_path(text: &str, root: &Path, files: &Path) -> PathBuf {
    PathBuf::from(expand(text, root, files))
}

fn build(input: &Input, root: &Path, files: &Path) -> (Sandbox, Vec<String>, String, String, f64) {
    for folder in &input.setup.dirs {
        fs::create_dir_all(root.join(folder)).expect("create fixture folder");
    }
    for (name, content) in &input.setup.files {
        let path = root.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent");
        }
        fs::write(path, content).expect("write fixture file");
    }
    for (name, target) in &input.setup.symlinks {
        let path = root.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create symlink parent");
        }
        let target = expand(target, root, files);
        if let Err(error) = symlink(&target, &path) {
            panic!("create fixture symlink {} -> {}: {error}", path.display(), target);
        }
    }
    let raw = &input.sandbox;
    let ordered_paths = |pairs: &[(String, String)]| {
        pairs
            .iter()
            .map(|(key, value)| {
                (
                    expand(key, root, files),
                    expand_path(value, root, files),
                )
            })
            .collect::<OrderedMap<PathBuf>>()
    };
    let sandbox = Sandbox {
        workspace: expand_path(&raw.workspace, root, files),
        writable: raw.writable,
        home: raw.home.as_deref().map(|value| expand_path(value, root, files)),
        git_dir: raw
            .git_dir
            .as_deref()
            .map(|value| expand_path(value, root, files)),
        readonly: ordered_paths(&raw.readonly),
        sockets: ordered_paths(&raw.sockets),
        tools: raw
            .tools
            .iter()
            .map(|value| expand(value, root, files))
            .collect(),
        env: raw
            .env
            .iter()
            .map(|(key, value)| {
                (
                    expand(key, root, files),
                    expand(value, root, files),
                )
            })
            .collect(),
        masked: raw.masked.clone(),
        proxy: raw
            .proxy
            .as_ref()
            .map(|(port, path)| (*port, expand(path, root, files))),
        packages: raw
            .packages
            .as_deref()
            .map(|value| expand_path(value, root, files)),
        layers: ordered_paths(&raw.layers),
        limits: raw.limits.clone(),
    };
    (
        sandbox,
        input.command.clone(),
        input.unit.clone(),
        input.slice.clone(),
        input.timeout,
    )
}

#[test]
fn test_command_line_arguments_match_the_reference() {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("sandbox");
    let mut paths: Vec<PathBuf> = fs::read_dir(&folder)
        .expect("read sandbox fixture folder")
        .map(|entry| entry.expect("fixture entry").path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no sandbox fixtures");
    let files = ai_council::package_dir().join("sandbox_files");
    for path in paths {
        let fixture: Fixture = serde_json::from_str(
            &fs::read_to_string(&path).expect("read sandbox fixture"),
        )
        .expect("parse sandbox fixture");
        let temp = tempfile::tempdir().expect("create fixture root");
        let root = temp.path();
        let (sandbox, command, unit, slice, timeout) = build(&fixture.input, root, &files);
        let actual = command_line(&sandbox, &command, &unit, &slice, timeout);
        let root_text = root.to_string_lossy().into_owned();
        let files_text = files.to_string_lossy().into_owned();
        let normalized: Vec<String> = actual
            .into_iter()
            .map(|arg| {
                let arg = arg.into_string().expect("fixture argument is UTF-8");
                arg.replace(&files_text, "{FILES}")
                    .replace(&root_text, "{TMP}")
            })
            .collect();
        let name = fixture.name.clone();
        let expected = expected_for_host(fixture.expected_argv, &sandbox, &root_text);
        assert_eq!(normalized, expected, "arguments differ for {name}");
    }
}

fn is_java_mount(args: &[String], index: usize) -> bool {
    if index + 2 >= args.len() {
        return false;
    }
    let flag = &args[index];
    let source = &args[index + 1];
    let target = &args[index + 2];
    flag == "--ro-bind-try"
        && source == target
        && source.starts_with("/etc/java-")
        && source.ends_with("-openjdk")
}

fn is_certificate_mount(args: &[String], index: usize) -> bool {
    if index + 2 >= args.len() {
        return false;
    }
    let flag = &args[index];
    let source = &args[index + 1];
    let target = &args[index + 2];
    let certificate = source.ends_with("/packages/registries.pem")
        || source.ends_with("/packages/cacerts");
    let trusted = target == "/etc/ssl/certs/ca-certificates.crt"
        || target == "/etc/ssl/certs/java/cacerts";
    flag == "--ro-bind" && certificate && trusted
}

fn current_java_args() -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/etc") else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(middle) = name.strip_prefix("java-") {
            if middle.strip_suffix("-openjdk").is_some() {
                found.extend([
                    "--ro-bind-try".to_string(),
                    format!("/etc/{name}"),
                    format!("/etc/{name}"),
                ]);
            }
        }
    }
    found
}

fn expected_for_host(
    recorded: Vec<String>,
    box_: &Sandbox,
    root_text: &str,
) -> Vec<String> {
    let mut args = Vec::with_capacity(recorded.len());
    let mut index = 0;
    while index < recorded.len() {
        if is_java_mount(&recorded, index) || is_certificate_mount(&recorded, index) {
            index += 3;
        } else {
            args.push(recorded[index].clone());
            index += 1;
        }
    }
    let java = current_java_args();
    if !java.is_empty() {
        let anchor = (0..args.len().saturating_sub(2))
            .find(|&at| {
                args[at] == "--ro-bind-try"
                    && args[at + 1] == "/etc/ssl/certs"
                    && args[at + 2] == "/etc/ssl/certs"
            })
            .map(|at| at + 3)
            .expect("fixture has the ssl/certs mount");
        args.splice(anchor..anchor, java);
    }
    if let Some(packages) = &box_.packages {
        let mut certificates = Vec::new();
        for (target, name) in [
            ("/etc/ssl/certs/ca-certificates.crt", "registries.pem"),
            ("/etc/ssl/certs/java/cacerts", "cacerts"),
        ] {
            let source = packages.join(name);
            if Path::new(target).exists() && source.exists() {
                certificates.extend([
                    "--ro-bind".to_string(),
                    source.to_string_lossy().replace(root_text, "{TMP}"),
                    target.to_string(),
                ]);
            }
        }
        if !certificates.is_empty() {
            let at = args
                .iter()
                .position(|arg| arg == "/opt/council/maven.xml")
                .expect("fixture has maven.xml mount");
            args.splice(at + 1..at + 1, certificates);
        }
    }
    args
}

#[test]
fn test_invalid_utf8_secret_name_is_preserved() {
    let temp = tempfile::tempdir().expect("create workspace");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).expect("create workspace folder");
    let mut name = OsString::from("secret-");
    name.push(OsStr::from_bytes(b"\xff.key"));
    fs::write(workspace.join(&name), "KEY\n").expect("write secret");
    let box_ = Sandbox {
        workspace: workspace.clone(),
        writable: true,
        ..Default::default()
    };
    let argv = command_line(&box_, &[], "aic-invalid.scope", "aictest.slice", 30.0);
    let mut expected = OsString::from("/work/");
    expected.push(&name);
    let destinations: Vec<&OsString> = argv
        .iter()
        .filter(|arg| arg.as_os_str().as_bytes().ends_with(name.as_bytes()))
        .collect();
    assert_eq!(destinations.len(), 1, "secret mount not found");
    assert_eq!(
        destinations[0].as_os_str().as_bytes(),
        expected.as_os_str().as_bytes()
    );
}

#[tokio::test]
async fn test_supervise_collects_output_stdin_and_exit_code() {
    let argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        "cat; echo err >&2; exit 3".to_string(),
    ];
    let result = supervise(
        &argv,
        "aic-supervise-test.scope",
        10.0,
        1000,
        b"hello\n",
        None,
        CancellationToken::new(),
    )
    .await
    .expect("run command");
    assert_eq!(result.exit_code, 3);
    assert_eq!(result.output, "hello\nerr\n");
    assert!(!result.timed_out);
    assert!(!result.truncated);
}

#[tokio::test]
async fn test_supervise_truncates_after_the_limit() {
    let argv = vec!["sh".to_string(), "-c".to_string(), "printf abcdef".to_string()];
    let result = supervise(
        &argv,
        "aic-supervise-truncate.scope",
        10.0,
        3,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    .expect("run command");
    assert!(result.truncated);
    assert_eq!(result.exit_code, 124);
    assert_ne!(result.output, "");
}

#[tokio::test]
async fn test_supervise_does_not_start_when_already_cancelled() {
    let temp = tempfile::tempdir().expect("create marker folder");
    let marker = temp.path().join("started");
    let argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("touch {}", marker.display()),
    ];
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = supervise(
        &argv,
        "aic-cancelled.scope",
        10.0,
        1000,
        &[],
        None,
        cancel,
    )
    .await
    .expect("cancelled result");
    assert!(!marker.exists(), "command started after cancellation");
    assert_ne!(result.exit_code, 0);
}

#[tokio::test]
async fn test_dropping_supervise_ends_the_process_tree() {
    let long = format!("9{}", std::process::id());
    let argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("sleep {long} & sleep {long}"),
    ];
    let future = supervise(
        &argv,
        "aic-dropped.scope",
        30.0,
        1000,
        &[],
        None,
        CancellationToken::new(),
    );
    let ended = tokio::time::timeout(std::time::Duration::from_millis(300), future).await;
    assert!(ended.is_err(), "supervise ended before being dropped");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let output = std::process::Command::new("pgrep")
        .args(["-f", &format!("sleep {long}")])
        .output()
        .expect("run pgrep");
    assert!(
        output.stdout.is_empty(),
        "still running: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[tokio::test]
async fn test_supervise_refuses_a_concurrent_call_with_the_same_unit() {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().expect("create marker folder");
    let marker = temp.path().join("started");
    let unit = format!("aic-concurrent-{}.scope", std::process::id());
    let first_argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("touch '{}'; sleep 30", marker.display()),
    ];
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let task_unit = unit.clone();
    let task = tokio::spawn(async move {
        supervise(&first_argv, &task_unit, 30.0, 1000, &[], None, token).await
    });
    let started = Instant::now();
    while !marker.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "first command did not start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let second_argv = vec!["sh".to_string(), "-c".to_string(), "true".to_string()];
    let error = supervise(
        &second_argv,
        &unit,
        10.0,
        1000,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    .expect_err("concurrent unit was accepted");
    assert!(
        error.why.contains("already exists"),
        "unexpected error: {}",
        error.why
    );
    assert!(!task.is_finished(), "first command stopped early");
    cancel.cancel();
    let first = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("first command stopped")
        .expect("join first command")
        .expect("cancelled result");
    assert_eq!(first.exit_code, -9);

    let third_argv = vec!["sh".to_string(), "-c".to_string(), "echo ok".to_string()];
    let third = supervise(
        &third_argv,
        &unit,
        10.0,
        1000,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    .expect("unit reservation was not released");
    assert_eq!(third.exit_code, 0);
    assert_eq!(third.output, "ok\n");
}
