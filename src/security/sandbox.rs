//! Python module: `security/sandbox.py`.
//!
//! Runs untrusted commands without network, home directory or credentials, and with hard resource limits.

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::unistd::{pipe2, read};
use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use tokio::io::unix::AsyncFd;
use tokio_util::sync::CancellationToken;

use crate::compat;
use crate::config::{OrderedMap, deserialize_float, deserialize_int, deserialize_table};
use crate::models::new_id;
use crate::package_dir;
use crate::security::packages::SOCKET;
use crate::security::protected::secret_files;
use crate::security::tools::search_path;

pub static FILES: LazyLock<PathBuf> = LazyLock::new(|| package_dir().join("sandbox_files"));
pub const HOME: &str = "/home/worker";
pub const WORK: &str = "/work";
const ETC: &[&str] = &[
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "alternatives",
    "localtime",
    "ssl/certs",
];

const PACKAGES: &str = "/run/packages";
const PROXY: u16 = 4142;
pub const CERTIFICATE: &str = "/run/packages/registries.pem";
const DOWNLOAD_KEYS: &[(&str, &str)] = &[
    ("HTTP_PROXY", "http://127.0.0.1:4142"),
    ("http_proxy", "http://127.0.0.1:4142"),
    ("HTTPS_PROXY", "http://127.0.0.1:4142"),
    ("https_proxy", "http://127.0.0.1:4142"),
    ("NO_PROXY", "localhost,127.0.0.1,::1"),
    ("no_proxy", "localhost,127.0.0.1,::1"),
    ("SSL_CERT_FILE", "/run/packages/registries.pem"),
    ("REQUESTS_CA_BUNDLE", "/run/packages/registries.pem"),
    ("NODE_EXTRA_CA_CERTS", "/run/packages/registries.pem"),
    ("MAVEN_ARGS", "--global-settings /opt/council/maven.xml"),
    (
        "GRADLE_OPTS",
        "-Dhttps.proxyHost=127.0.0.1 -Dhttps.proxyPort=4142",
    ),
    ("UV_PYTHON_DOWNLOADS", "never"),
    ("UV_LINK_MODE", "copy"),
    ("PIP_DISABLE_PIP_VERSION_CHECK", "1"),
];
// Where programs look for certificates that do not know the variable above.
const TRUSTED: &[(&str, &str)] = &[
    ("/etc/ssl/certs/ca-certificates.crt", "registries.pem"),
    ("/etc/ssl/certs/java/cacerts", "cacerts"),
];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Limits {
    pub memory_mb: i64,
    pub cpus: f64,
    pub processes: i64,
    /// Enough for the list of all Haskell packages.
    pub file_mb: i64,
    pub tmp_mb: i64,
    pub output_bytes: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsRaw {
    #[serde(default = "default_memory_mb", deserialize_with = "deserialize_int")]
    memory_mb: i64,
    #[serde(default = "default_cpus", deserialize_with = "deserialize_float")]
    cpus: f64,
    #[serde(default = "default_processes", deserialize_with = "deserialize_int")]
    processes: i64,
    #[serde(default = "default_file_mb", deserialize_with = "deserialize_int")]
    file_mb: i64,
    #[serde(default = "default_tmp_mb", deserialize_with = "deserialize_int")]
    tmp_mb: i64,
    #[serde(default = "default_output_bytes", deserialize_with = "deserialize_int")]
    output_bytes: i64,
}

impl<'de> Deserialize<'de> for Limits {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: LimitsRaw = deserialize_table(deserializer, "Limits")?;
        Ok(Self {
            memory_mb: raw.memory_mb,
            cpus: raw.cpus,
            processes: raw.processes,
            file_mb: raw.file_mb,
            tmp_mb: raw.tmp_mb,
            output_bytes: raw.output_bytes,
        })
    }
}

fn default_memory_mb() -> i64 {
    4096
}
fn default_cpus() -> f64 {
    2.0
}
fn default_processes() -> i64 {
    512
}
fn default_file_mb() -> i64 {
    1536
}
fn default_tmp_mb() -> i64 {
    1024
}
fn default_output_bytes() -> i64 {
    4_000_000
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_mb: default_memory_mb(),
            cpus: default_cpus(),
            processes: default_processes(),
            file_mb: default_file_mb(),
            tmp_mb: default_tmp_mb(),
            output_bytes: default_output_bytes(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sandbox {
    pub workspace: PathBuf,
    pub writable: bool,
    /// Kept between turns of one task, for native sessions; otherwise empty and in memory.
    pub home: Option<PathBuf>,
    /// Shown read-only, so `git diff` and `git log` work.
    pub git_dir: Option<PathBuf>,
    /// Path inside -> trusted path outside.
    pub readonly: OrderedMap<PathBuf>,
    pub sockets: OrderedMap<PathBuf>,
    /// Folders accepted by `check_tools`, shown under their own path.
    pub tools: Vec<String>,
    pub env: OrderedMap<String>,
    /// Workspace paths replaced by nothing.
    pub masked: Vec<String>,
    pub proxy: Option<(u16, String)>,
    /// The folder of a `packages.Way`.
    pub packages: Option<PathBuf>,
    /// Like `readonly`, but changes are possible and then lost.
    pub layers: OrderedMap<PathBuf>,
    pub limits: Limits,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self {
            workspace: PathBuf::new(),
            writable: false,
            home: None,
            git_dir: None,
            readonly: OrderedMap::new(),
            sockets: OrderedMap::new(),
            tools: Vec::new(),
            env: OrderedMap::new(),
            masked: Vec::new(),
            proxy: None,
            packages: None,
            layers: OrderedMap::new(),
            limits: Limits::default(),
        }
    }
}

impl Sandbox {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completed {
    pub exit_code: i64,
    pub output: String,
    pub seconds: f64,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub truncated: bool,
    /// Registries of packages that did not answer, see `supplies.py`.
    #[serde(default)]
    pub unreachable: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{why}")]
pub struct SandboxUnavailable {
    pub why: String,
    /// Also of the program itself, if it was started after all.
    pub output: String,
}

impl SandboxUnavailable {
    pub fn new(why: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            output: output.into(),
        }
    }
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn which(program: &str) -> Option<PathBuf> {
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

pub fn missing_tools() -> Vec<String> {
    ["bwrap", "systemd-run", "prlimit", "setpriv", "openssl"]
        .into_iter()
        .filter(|tool| which(tool).is_none())
        .map(str::to_string)
        .collect()
}

/// Runs what follows in a systemd scope with hard limits, below the slice that the kill switch stops.
pub fn scope(lim: &Limits, unit: &str, slice_: &str, timeout: f64) -> Vec<String> {
    let cpu = compat::round_half_even(lim.cpus * 100.0);
    let runtime = compat::round_half_even(timeout) + 30;
    let fsize = i128::from(lim.file_mb) * 1024 * 1024;
    vec![
        "systemd-run".to_string(),
        "--user".to_string(),
        "--scope".to_string(),
        "--quiet".to_string(),
        "--collect".to_string(),
        format!("--slice={slice_}"),
        format!("--unit={unit}"),
        "-p".to_string(),
        format!("MemoryMax={}M", lim.memory_mb),
        "-p".to_string(),
        "MemorySwapMax=0".to_string(),
        "-p".to_string(),
        format!("TasksMax={}", lim.processes),
        "-p".to_string(),
        format!("CPUQuota={cpu}%"),
        "-p".to_string(),
        format!("RuntimeMaxSec={runtime}"),
        "--".to_string(),
        "prlimit".to_string(),
        format!("--fsize={fsize}"),
        "--core=0".to_string(),
        "--".to_string(),
    ]
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn java_etc_entries() -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/etc") else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(middle) = name.strip_prefix("java-") {
            if middle.strip_suffix("-openjdk").is_some() {
                found.push(name);
            }
        }
    }
    found
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

pub fn command_line(
    box_: &Sandbox,
    command: &[String],
    unit: &str,
    slice_: &str,
    timeout: f64,
) -> Vec<String> {
    let lim = &box_.limits;
    let tmp_size = i128::from(lim.tmp_mb) * 1024 * 1024;
    let mut b: Vec<String> = vec![
        "bwrap".to_string(),
        "--unshare-all".to_string(),
        "--unshare-user".to_string(),
        "--disable-userns".to_string(),
        "--die-with-parent".to_string(),
        "--new-session".to_string(),
        "--cap-drop".to_string(),
        "ALL".to_string(),
        "--hostname".to_string(),
        "sandbox".to_string(),
        "--clearenv".to_string(),
        "--ro-bind".to_string(),
        "/usr".to_string(),
        "/usr".to_string(),
        "--symlink".to_string(),
        "usr/bin".to_string(),
        "/bin".to_string(),
        "--symlink".to_string(),
        "usr/sbin".to_string(),
        "/sbin".to_string(),
        "--symlink".to_string(),
        "usr/lib".to_string(),
        "/lib".to_string(),
        "--symlink".to_string(),
        "usr/lib64".to_string(),
        "/lib64".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--size".to_string(),
        tmp_size.to_string(),
        "--tmpfs".to_string(),
        "/tmp".to_string(),
        "--dir".to_string(),
        "/run".to_string(),
        "--dir".to_string(),
        "/etc".to_string(),
        "--ro-bind".to_string(),
        path_text(&FILES.join("passwd")),
        "/etc/passwd".to_string(),
        "--ro-bind".to_string(),
        path_text(&FILES.join("entry.py")),
        "/opt/council/entry.py".to_string(),
    ];
    for name in ETC
        .iter()
        .map(|name| (*name).to_string())
        .chain(java_etc_entries())
    {
        b.extend([
            "--ro-bind-try".to_string(),
            format!("/etc/{name}"),
            format!("/etc/{name}"),
        ]);
    }
    if let Some(home) = &box_.home {
        b.extend([
            "--bind".to_string(),
            path_text(home),
            HOME.to_string(),
        ]);
    } else {
        b.extend([
            "--size".to_string(),
            tmp_size.to_string(),
            "--tmpfs".to_string(),
            HOME.to_string(),
        ]);
    }
    for (inside, outside) in box_.layers.iter() {
        b.extend([
            "--overlay-src".to_string(),
            path_text(outside),
            "--tmp-overlay".to_string(),
            inside.clone(),
        ]);
    }
    b.extend([
        if box_.writable {
            "--bind".to_string()
        } else {
            "--ro-bind".to_string()
        },
        path_text(&box_.workspace),
        WORK.to_string(),
    ]);
    let git = box_.workspace.join(".git");
    if git.exists() {
        b.extend([
            "--ro-bind".to_string(),
            path_text(&git),
            format!("{WORK}/.git"),
        ]);
    }
    if let Some(git_dir) = &box_.git_dir {
        b.extend([
            "--ro-bind".to_string(),
            path_text(git_dir),
            path_text(git_dir),
        ]);
    }
    for name in &box_.masked {
        let path = box_.workspace.join(name);
        if is_symlink(&path) || !path.exists() {
            continue;
        }
        if path.is_dir() {
            b.extend(["--tmpfs".to_string(), format!("{WORK}/{name}")]);
        } else {
            b.extend([
                "--ro-bind".to_string(),
                path_text(&FILES.join("empty")),
                format!("{WORK}/{name}"),
            ]);
        }
    }
    for path in secret_files(&box_.workspace) {
        if is_symlink(&path) {
            continue;
        }
        let relative = path
            .strip_prefix(&box_.workspace)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        b.extend([
            "--ro-bind".to_string(),
            path_text(&FILES.join("empty")),
            format!("{WORK}/{relative}"),
        ]);
    }
    let mut mounts: OrderedMap<PathBuf> = OrderedMap::new();
    for tool in &box_.tools {
        mounts.insert(tool.clone(), PathBuf::from(tool));
    }
    for (inside, outside) in box_.readonly.iter() {
        mounts.insert(inside.clone(), outside.clone());
    }
    for (inside, outside) in box_.sockets.iter() {
        mounts.insert(inside.clone(), outside.clone());
    }
    for (inside, outside) in mounts.iter() {
        b.extend([
            "--ro-bind".to_string(),
            path_text(outside),
            inside.clone(),
        ]);
    }
    if let Some(packages) = &box_.packages {
        b.extend([
            "--ro-bind".to_string(),
            path_text(packages),
            PACKAGES.to_string(),
            "--ro-bind".to_string(),
            path_text(&FILES.join("maven.xml")),
            "/opt/council/maven.xml".to_string(),
        ]);
        for (path, name) in TRUSTED {
            if Path::new(path).exists() && packages.join(name).exists() {
                b.extend([
                    "--ro-bind".to_string(),
                    path_text(&packages.join(name)),
                    (*path).to_string(),
                ]);
            }
        }
    }
    let mut path_parts = vec!["/opt/council/bin".to_string()];
    path_parts.extend(search_path(&box_.tools));
    path_parts.push("/usr/local/bin".to_string());
    path_parts.push("/usr/bin".to_string());
    let path = path_parts.join(":");
    let mut env: OrderedMap<String> = OrderedMap::new();
    for (key, value) in [
        ("HOME", HOME),
        ("PATH", path.as_str()),
        ("LANG", "C.UTF-8"),
        ("TERM", "dumb"),
        ("NO_COLOR", "1"),
        ("CI", "1"),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("PYTHONDONTWRITEBYTECODE", "1"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "safe.directory"),
        ("GIT_CONFIG_VALUE_0", "*"),
    ] {
        env.insert(key.to_string(), value.to_string());
    }
    if box_.packages.is_some() {
        for (key, value) in DOWNLOAD_KEYS {
            env.insert((*key).to_string(), (*value).to_string());
        }
    }
    for (key, value) in box_.env.iter() {
        env.insert(key.clone(), value.clone());
    }
    for (key, value) in env.iter() {
        b.extend(["--setenv".to_string(), key.clone(), value.clone()]);
    }
    b.extend([
        "--chdir".to_string(),
        WORK.to_string(),
        "--".to_string(),
        "python3".to_string(),
        "-I".to_string(),
        "/opt/council/entry.py".to_string(),
    ]);
    let package_proxy = box_.packages.as_ref().map(|_| {
        (
            PROXY,
            format!("{PACKAGES}/{SOCKET}"),
        )
    });
    for (port, path) in [box_.proxy.clone(), package_proxy].into_iter().flatten() {
        b.extend([
            "--proxy".to_string(),
            port.to_string(),
            path,
        ]);
    }
    let mut argv = scope(lim, unit, slice_, timeout);
    argv.extend(b);
    argv.push("--".to_string());
    argv.extend(command.iter().cloned());
    argv
}

pub async fn run(
    box_: &Sandbox,
    command: &[String],
    timeout: f64,
    slice_: &str,
    log: Option<&Path>,
    cancel: CancellationToken,
) -> Result<Completed, SandboxUnavailable> {
    let missing = missing_tools();
    if !missing.is_empty() {
        return Err(SandboxUnavailable::new(
            format!("not installed: {}", missing.join(", ")),
            "",
        ));
    }
    let unit = format!("{}.scope", new_id("aic"));
    let box_clone = box_.clone();
    let command_owned = command.to_vec();
    let unit_owned = unit.clone();
    let slice_owned = slice_.to_string();
    let argv = tokio::task::spawn_blocking(move || {
        command_line(&box_clone, &command_owned, &unit_owned, &slice_owned, timeout)
    })
    .await
    .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    supervise(
        &argv,
        &unit,
        timeout,
        box_.limits.output_bytes,
        &[],
        log,
        cancel,
    )
    .await
}

pub async fn supervise(
    argv: &[String],
    unit: &str,
    timeout: f64,
    max_output: i64,
    stdin: &[u8],
    log: Option<&Path>,
    cancel: CancellationToken,
) -> Result<Completed, SandboxUnavailable> {
    let started = Instant::now();
    if argv.is_empty() {
        return Err(SandboxUnavailable::new("no command", ""));
    }
    let (read_fd, write_fd) = pipe2(OFlag::O_CLOEXEC)
        .map_err(|error| SandboxUnavailable::new(io::Error::from_raw_os_error(error as i32).to_string(), ""))?;
    let child_out = write_fd
        .try_clone()
        .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    let child_err = write_fd
        .try_clone()
        .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    fcntl(&read_fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))
        .map_err(|error| SandboxUnavailable::new(io::Error::from_raw_os_error(error as i32).to_string(), ""))?;
    let mut command = tokio::process::Command::new(&argv[0]);
    command.args(&argv[1..]);
    command.stdout(Stdio::from(fs::File::from(child_out)));
    command.stderr(Stdio::from(fs::File::from(child_err)));
    if stdin.is_empty() {
        command.stdin(Stdio::null());
    } else {
        command.stdin(Stdio::piped());
    }
    drop(write_fd);
    let spawned = command.spawn();
    drop(command);
    let mut process = match spawned {
        Ok(process) => process,
        Err(error) => return Err(SandboxUnavailable::new(error.to_string(), "")),
    };
    // SAFETY: the AsyncFd takes ownership of this valid pipe descriptor and never replaces it.
    let async_fd = unsafe { AsyncFd::register(read_fd) }
        .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    let writing = match process.stdin.take() {
        Some(mut child_stdin) if !stdin.is_empty() => {
            let data = stdin.to_vec();
            Some(tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = child_stdin.write_all(&data).await;
                let _ = child_stdin.shutdown().await;
            }))
        }
        _ => None,
    };
    let deadline = tokio::time::Instant::now()
        + Duration::from_secs_f64(if timeout.is_finite() { timeout.max(0.0) } else { 0.0 });
    let mut output: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut timed_out = false;
    let mut eof = false;
    let mut read_error: Option<io::Error> = None;
    let mut status: Option<std::process::ExitStatus> = None;
    loop {
        let ready = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                timed_out = true;
                break;
            }
            ready = async_fd.readable() => ready,
        };
        let mut guard = match ready {
            Ok(guard) => guard,
            Err(error) => {
                read_error = Some(error);
                break;
            }
        };
        let mut buffer = [0u8; 65536];
        let result = guard.try_io(|inner| {
            read(inner.get_ref(), &mut buffer)
                .map_err(|error| io::Error::from_raw_os_error(error as i32))
        });
        match result {
            Ok(Ok(0)) => {
                eof = true;
                break;
            }
            Ok(Ok(count)) => {
                output.extend_from_slice(&buffer[..count]);
                if output.len() as i64 > max_output {
                    truncated = true;
                    break;
                }
            }
            Ok(Err(error)) => {
                read_error = Some(error);
                break;
            }
            Err(_) => continue,
        }
    }
    if eof && !truncated && !timed_out && read_error.is_none() {
        let waited = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            _ = tokio::time::sleep_until(deadline) => {
                timed_out = true;
                None
            }
            result = process.wait() => Some(result),
        };
        if let Some(result) = waited {
            match result {
                Ok(found) => status = Some(found),
                Err(error) => read_error = Some(error),
            }
        }
    }
    if let Some(handle) = writing {
        handle.abort();
        let _ = handle.await;
    }
    stop(unit, &mut process).await;
    if let Ok(Some(found)) = process.try_wait() {
        status = Some(found);
    }
    if let Some(error) = read_error {
        return Err(SandboxUnavailable::new(error.to_string(), ""));
    }
    if let Some(log) = log {
        tokio::fs::write(log, &output)
            .await
            .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    }
    let text = String::from_utf8_lossy(&output).into_owned();
    let return_code = status.map(exit_code_of).unwrap_or(0);
    if return_code != 0 && (text.starts_with("bwrap:") || text.starts_with("Failed to")) {
        let why: String = text.trim().chars().take(500).collect();
        return Err(SandboxUnavailable::new(why, text));
    }
    let seconds = compat::round_half_even((started.elapsed().as_secs_f64()) * 100.0) as f64 / 100.0;
    Ok(Completed {
        exit_code: if timed_out || truncated { 124 } else { return_code },
        output: text,
        seconds,
        timed_out,
        truncated,
        unreachable: Vec::new(),
    })
}

fn exit_code_of(status: std::process::ExitStatus) -> i64 {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = status.code() {
        i64::from(code)
    } else if let Some(signal) = status.signal() {
        -i64::from(signal)
    } else {
        0
    }
}

pub async fn stop(unit: &str, process: &mut tokio::process::Child) {
    let _ = systemctl(&["kill", "--signal=SIGKILL", unit]).await;
    match tokio::time::timeout(Duration::from_secs(10), process.wait()).await {
        Ok(_) => {}
        Err(_) => {
            let _ = process.kill().await;
        }
    }
    let _ = systemctl(&["stop", unit]).await;
}

async fn systemctl(args: &[&str]) -> i64 {
    let status = tokio::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    match status {
        Ok(status) => status.code().map(i64::from).unwrap_or(-1),
        Err(_) => -1,
    }
}

/// The hard part of the kill switch: end every sandbox of this installation.
pub async fn kill_all(slice_: &str) {
    let _ = systemctl(&["kill", "--signal=SIGKILL", slice_]).await;
    let _ = systemctl(&["stop", slice_]).await;
}
