//! Python module: `security/sandbox.py`.
//!
//! Runs untrusted commands without network, home directory or credentials, and with hard resource limits.

use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, Uid, pipe2, read};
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
static OWNED_UNITS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct UnitReservation {
    unit: String,
    _lock_file: fs::File,
}

impl UnitReservation {
    fn acquire(unit: &str) -> Result<Self, SandboxUnavailable> {
        let mut owned = OWNED_UNITS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !owned.insert(unit.to_string()) {
            return Err(SandboxUnavailable::new(
                format!("unit {unit} already exists"),
                "",
            ));
        }
        match lock_unit(unit) {
            Ok(Some(lock_file)) => Ok(Self {
                unit: unit.to_string(),
                _lock_file: lock_file,
            }),
            Ok(None) => {
                owned.remove(unit);
                Err(SandboxUnavailable::new(
                    format!("unit {unit} already exists"),
                    "",
                ))
            }
            Err(error) => {
                owned.remove(unit);
                Err(error)
            }
        }
    }
}

impl Drop for UnitReservation {
    fn drop(&mut self) {
        let mut owned = OWNED_UNITS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        owned.remove(&self.unit);
    }
}

fn unit_lock_offset(unit: &str) -> i64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in unit.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash & 0x3fff_ffff_ffff_ffff) as i64
}

fn unit_lock_path() -> PathBuf {
    let uid = Uid::effective().as_raw();
    let dir = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| {
            path.is_absolute()
                && fs::metadata(path)
                    .map(|meta| meta.is_dir() && meta.uid() == uid)
                    .unwrap_or(false)
        })
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join(format!("ai-council-sandbox-{uid}.lock"))
}

fn lock_unit(unit: &str) -> Result<Option<fs::File>, SandboxUnavailable> {
    let uid = Uid::effective().as_raw();
    let path = unit_lock_path();
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|error| {
            SandboxUnavailable::new(
                format!("open {}: {error}", path.display()),
                "",
            )
        })?;
    let meta = file.metadata().map_err(|error| {
        SandboxUnavailable::new(format!("stat {}: {error}", path.display()), "")
    })?;
    if !meta.is_file() || meta.uid() != uid {
        return Err(SandboxUnavailable::new(
            format!("unsafe lock file {}", path.display()),
            "",
        ));
    }
    let mut lock: nix::libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = nix::libc::F_WRLCK as _;
    lock.l_whence = nix::libc::SEEK_SET as _;
    lock.l_start = unit_lock_offset(unit);
    lock.l_len = 1;
    match fcntl(&file, FcntlArg::F_OFD_SETLK(&lock)) {
        Ok(_) => Ok(Some(file)),
        Err(Errno::EAGAIN) | Err(Errno::EACCES) => Ok(None),
        Err(error) => Err(SandboxUnavailable::new(
            format!("lock unit {unit}: {error}"),
            "",
        )),
    }
}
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

fn work_path(relative: impl AsRef<Path>) -> OsString {
    let mut path = OsString::from(WORK);
    path.push("/");
    path.push(relative.as_ref().as_os_str());
    path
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
) -> Vec<OsString> {
    let lim = &box_.limits;
    let tmp_size = i128::from(lim.tmp_mb) * 1024 * 1024;
    let mut b: Vec<OsString> = vec![
        "bwrap".into(),
        "--unshare-all".into(),
        "--unshare-user".into(),
        "--disable-userns".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
        "--cap-drop".into(),
        "ALL".into(),
        "--hostname".into(),
        "sandbox".into(),
        "--clearenv".into(),
        "--ro-bind".into(),
        "/usr".into(),
        "/usr".into(),
        "--symlink".into(),
        "usr/bin".into(),
        "/bin".into(),
        "--symlink".into(),
        "usr/sbin".into(),
        "/sbin".into(),
        "--symlink".into(),
        "usr/lib".into(),
        "/lib".into(),
        "--symlink".into(),
        "usr/lib64".into(),
        "/lib64".into(),
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--size".into(),
        tmp_size.to_string().into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--dir".into(),
        "/run".into(),
        "--dir".into(),
        "/etc".into(),
        "--ro-bind".into(),
        FILES.join("passwd").as_os_str().to_os_string(),
        "/etc/passwd".into(),
        "--ro-bind".into(),
        FILES.join("entry.py").as_os_str().to_os_string(),
        "/opt/council/entry.py".into(),
    ];
    for name in ETC
        .iter()
        .map(|name| (*name).to_string())
        .chain(java_etc_entries())
    {
        b.extend([
            "--ro-bind-try".into(),
            format!("/etc/{name}").into(),
            format!("/etc/{name}").into(),
        ]);
    }
    if let Some(home) = &box_.home {
        b.extend([
            "--bind".into(),
            home.as_os_str().to_os_string(),
            HOME.into(),
        ]);
    } else {
        b.extend([
            "--size".into(),
            tmp_size.to_string().into(),
            "--tmpfs".into(),
            HOME.into(),
        ]);
    }
    for (inside, outside) in box_.layers.iter() {
        b.extend([
            "--overlay-src".into(),
            outside.as_os_str().to_os_string(),
            "--tmp-overlay".into(),
            inside.as_str().into(),
        ]);
    }
    b.extend([
        if box_.writable {
            "--bind".into()
        } else {
            "--ro-bind".into()
        },
        box_.workspace.as_os_str().to_os_string(),
        WORK.into(),
    ]);
    let git = box_.workspace.join(".git");
    if git.exists() {
        b.extend([
            "--ro-bind".into(),
            git.as_os_str().to_os_string(),
            format!("{WORK}/.git").into(),
        ]);
    }
    if let Some(git_dir) = &box_.git_dir {
        b.extend([
            "--ro-bind".into(),
            git_dir.as_os_str().to_os_string(),
            git_dir.as_os_str().to_os_string(),
        ]);
    }
    for name in &box_.masked {
        let path = box_.workspace.join(name);
        if is_symlink(&path) || !path.exists() {
            continue;
        }
        if path.is_dir() {
            b.extend(["--tmpfs".into(), work_path(Path::new(name))]);
        } else {
            b.extend([
                "--ro-bind".into(),
                FILES.join("empty").as_os_str().to_os_string(),
                work_path(Path::new(name)),
            ]);
        }
    }
    for path in secret_files(&box_.workspace) {
        if is_symlink(&path) {
            continue;
        }
        let relative = path.strip_prefix(&box_.workspace).unwrap_or(&path);
        b.extend([
            "--ro-bind".into(),
            FILES.join("empty").as_os_str().to_os_string(),
            work_path(relative),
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
            "--ro-bind".into(),
            outside.as_os_str().to_os_string(),
            inside.as_str().into(),
        ]);
    }
    if let Some(packages) = &box_.packages {
        b.extend([
            "--ro-bind".into(),
            packages.as_os_str().to_os_string(),
            PACKAGES.into(),
            "--ro-bind".into(),
            FILES.join("maven.xml").as_os_str().to_os_string(),
            "/opt/council/maven.xml".into(),
        ]);
        for (path, name) in TRUSTED {
            if Path::new(path).exists() && packages.join(name).exists() {
                b.extend([
                    "--ro-bind".into(),
                    packages.join(name).as_os_str().to_os_string(),
                    (*path).into(),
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
        b.extend([
            "--setenv".into(),
            key.as_str().into(),
            value.as_str().into(),
        ]);
    }
    b.extend([
        "--chdir".into(),
        WORK.into(),
        "--".into(),
        "python3".into(),
        "-I".into(),
        "/opt/council/entry.py".into(),
    ]);
    let package_proxy = box_
        .packages
        .as_ref()
        .map(|_| (PROXY, format!("{PACKAGES}/{SOCKET}")));
    for (port, path) in [box_.proxy.clone(), package_proxy].into_iter().flatten() {
        b.extend([
            "--proxy".into(),
            port.to_string().into(),
            path.into(),
        ]);
    }
    let mut argv: Vec<OsString> = scope(lim, unit, slice_, timeout)
        .into_iter()
        .map(OsString::from)
        .collect();
    argv.extend(b);
    argv.push("--".into());
    argv.extend(command.iter().map(|arg| OsString::from(arg.as_str())));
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
    let started = Instant::now();
    let missing = missing_tools();
    if !missing.is_empty() {
        return Err(SandboxUnavailable::new(
            format!("not installed: {}", missing.join(", ")),
            "",
        ));
    }
    if cancel.is_cancelled() {
        return Ok(cancelled_result(started));
    }
    let unit = format!("{}.scope", new_id("aic"));
    let box_clone = box_.clone();
    let command_owned = command.to_vec();
    let unit_owned = unit.clone();
    let slice_owned = slice_.to_string();
    let preparing = tokio::task::spawn_blocking(move || {
        command_line(&box_clone, &command_owned, &unit_owned, &slice_owned, timeout)
    });
    let argv = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(cancelled_result(started)),
        result = preparing => {
            result.map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?
        }
    };
    if cancel.is_cancelled() {
        return Ok(cancelled_result(started));
    }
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

fn seconds_since(started: Instant) -> f64 {
    compat::round_half_even(started.elapsed().as_secs_f64() * 100.0) as f64 / 100.0
}

fn cancelled_result(started: Instant) -> Completed {
    Completed {
        exit_code: -9,
        output: String::new(),
        seconds: seconds_since(started),
        timed_out: false,
        truncated: false,
        unreachable: Vec::new(),
    }
}

pub async fn supervise<S: AsRef<OsStr>>(
    argv: &[S],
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
    if cancel.is_cancelled() {
        return Ok(cancelled_result(started));
    }
    let _reservation = UnitReservation::acquire(unit)?;
    let free = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(cancelled_result(started)),
        free = unit_is_free(unit) => free,
    };
    let free = match free {
        Ok(free) => free,
        Err(error) => return Err(error),
    };
    if !free {
        return Err(SandboxUnavailable::new(
            format!("unit {unit} already exists"),
            "",
        ));
    }
    let (read_fd, write_fd) = pipe2(OFlag::O_CLOEXEC).map_err(|error| {
        SandboxUnavailable::new(
            io::Error::from_raw_os_error(error as i32).to_string(),
            "",
        )
    })?;
    let child_out = write_fd
        .try_clone()
        .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    let child_err = write_fd
        .try_clone()
        .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    fcntl(&read_fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(|error| {
        SandboxUnavailable::new(
            io::Error::from_raw_os_error(error as i32).to_string(),
            "",
        )
    })?;
    if cancel.is_cancelled() {
        return Ok(cancelled_result(started));
    }
    let mut command = tokio::process::Command::new(argv[0].as_ref());
    command.args(argv[1..].iter().map(|arg| arg.as_ref()));
    command.stdout(Stdio::from(fs::File::from(child_out)));
    command.stderr(Stdio::from(fs::File::from(child_err)));
    if stdin.is_empty() {
        command.stdin(Stdio::null());
    } else {
        command.stdin(Stdio::piped());
    }
    command.kill_on_drop(true);
    drop(write_fd);
    let spawned = command.spawn();
    drop(command);
    let mut process = match spawned {
        Ok(process) => process,
        Err(error) => return Err(SandboxUnavailable::new(error.to_string(), "")),
    };
    let mut guard = CleanupGuard {
        unit: unit.to_string(),
        pid: process.id(),
        armed: true,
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
    let mut cancelled = false;
    let mut eof = false;
    let mut read_error: Option<io::Error> = None;
    let mut status: Option<std::process::ExitStatus> = None;
    loop {
        let ready = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                timed_out = true;
                break;
            }
            ready = async_fd.readable() => ready,
        };
        let mut guard_fd = match ready {
            Ok(guard) => guard,
            Err(error) => {
                read_error = Some(error);
                break;
            }
        };
        let mut buffer = [0u8; 65536];
        let result = guard_fd.try_io(|inner| {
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
    if eof && !truncated && !timed_out && !cancelled && read_error.is_none() {
        let waited = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancelled = true;
                None
            }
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
    drop(async_fd);
    let stopped = stop(unit, &mut process).await;
    if stopped.is_ok() {
        guard.disarm();
    }
    if let Ok(Some(found)) = process.try_wait() {
        status = Some(found);
    }
    let text = String::from_utf8_lossy(&output).into_owned();
    if let Some(error) = read_error {
        return Err(SandboxUnavailable::new(error.to_string(), text));
    }
    if let Err(mut error) = stopped {
        if error.output.is_empty() {
            error.output = text;
        }
        return Err(error);
    }
    if let Some(log) = log {
        tokio::fs::write(log, &output)
            .await
            .map_err(|error| SandboxUnavailable::new(error.to_string(), text.clone()))?;
    }
    let return_code = if cancelled {
        -9
    } else {
        status.map(exit_code_of).unwrap_or(0)
    };
    if !cancelled
        && !timed_out
        && !truncated
        && return_code != 0
        && (text.starts_with("bwrap:") || text.starts_with("Failed to"))
    {
        let why: String = text.trim().chars().take(500).collect();
        return Err(SandboxUnavailable::new(why, text));
    }
    let seconds = seconds_since(started);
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

struct CleanupGuard {
    unit: String,
    pid: Option<u32>,
    armed: bool,
}

impl CleanupGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let _ = systemctl_blocking(&["kill", "--signal=SIGKILL", &self.unit]);
        if let Some(pid) = self.pid {
            if stat_fields(pid).is_some_and(|(_, parent)| parent == std::process::id()) {
                let _ = kill_tree(pid);
            }
        }
        let _ = systemctl_blocking(&["stop", &self.unit]);
        let _ = kill_scope_blocking(&self.unit);
    }
}

async fn systemctl_with_timeout(
    args: &[&str],
    limit: Duration,
) -> Result<i64, SandboxUnavailable> {
    let mut child = tokio::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) => Ok(status.code().map(i64::from).unwrap_or(-1)),
        Ok(Err(error)) => Err(SandboxUnavailable::new(error.to_string(), "")),
        Err(_) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
            Err(SandboxUnavailable::new(
                format!("systemctl --user {} timed out", args.join(" ")),
                "",
            ))
        }
    }
}

async fn systemctl(args: &[&str]) -> Result<i64, SandboxUnavailable> {
    systemctl_with_timeout(args, Duration::from_secs(2)).await
}

async fn show_property(unit: &str, name: &str) -> Result<String, SandboxUnavailable> {
    let mut command = tokio::process::Command::new("systemctl");
    command
        .arg("--user")
        .arg("show")
        .arg(format!("--property={name}"))
        .arg("--value")
        .arg(unit)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(2), command.output())
        .await
        .map_err(|_| {
            SandboxUnavailable::new(format!("systemctl --user show {unit} timed out"), "")
        })?
        .map_err(|error| SandboxUnavailable::new(error.to_string(), ""))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let why = if said.is_empty() {
            format!(
                "systemctl --user show {unit} exited {}",
                output.status.code().unwrap_or(-1)
            )
        } else {
            said
        };
        return Err(SandboxUnavailable::new(why, ""));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

async fn load_state(unit: &str) -> Result<String, SandboxUnavailable> {
    show_property(unit, "LoadState").await
}

async fn unit_is_free(unit: &str) -> Result<bool, SandboxUnavailable> {
    match load_state(unit).await {
        Ok(value) if !value.is_empty() && value != "not-found" => Ok(false),
        _ => Ok(live_scope_pids(unit)?.is_empty()),
    }
}

fn systemctl_blocking(args: &[&str]) -> i64 {
    use std::process::{Command as StdCommand, Stdio as StdStdio};
    let Ok(mut child) = StdCommand::new("systemctl")
        .arg("--user")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(StdStdio::null())
        .stdout(StdStdio::null())
        .stderr(StdStdio::null())
        .spawn()
    else {
        return -1;
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code().map(i64::from).unwrap_or(-1),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return -1;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return -1,
        }
    }
}

fn stat_fields_result(pid: u32) -> io::Result<Option<(char, u32)>> {
    let stat = match fs::read(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(nix::libc::ESRCH) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let Some(end) = stat.iter().rposition(|byte| *byte == b')') else {
        return Ok(None);
    };
    let mut fields = stat[end + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty());
    let Some(state) = fields.next().and_then(|field| field.first()).copied() else {
        return Ok(None);
    };
    let Some(ppid_bytes) = fields.next() else {
        return Ok(None);
    };
    let mut ppid: u32 = 0;
    for digit in ppid_bytes {
        if !digit.is_ascii_digit() {
            return Ok(None);
        }
        let Some(next) = ppid
            .checked_mul(10)
            .and_then(|value| value.checked_add(u32::from(digit - b'0')))
        else {
            return Ok(None);
        };
        ppid = next;
    }
    Ok(Some((state as char, ppid)))
}

fn stat_fields(pid: u32) -> Option<(char, u32)> {
    stat_fields_result(pid).ok().flatten()
}

fn descendants(root: u32) -> Vec<u32> {
    let mut parents: Vec<(u32, u32)> = Vec::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Ok(pid) = name.parse::<u32>() else {
                continue;
            };
            let Some((_, ppid)) = stat_fields(pid) else {
                continue;
            };
            parents.push((pid, ppid));
        }
    }
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(parent) = stack.pop() {
        for &(pid, ppid) in &parents {
            if ppid == parent && pid != root && !found.contains(&pid) {
                found.push(pid);
                stack.push(pid);
            }
        }
    }
    found
}

fn live_scope_pids(unit: &str) -> Result<Vec<u32>, SandboxUnavailable> {
    let me = std::process::id();
    let mut found = Vec::new();
    let entries = fs::read_dir("/proc")
        .map_err(|error| SandboxUnavailable::new(format!("read /proc: {error}"), ""))?;
    for entry in entries {
        let entry = entry
            .map_err(|error| SandboxUnavailable::new(format!("read /proc: {error}"), ""))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        let (state, _) = match stat_fields_result(pid) {
            Ok(Some(fields)) => fields,
            Ok(None) => continue,
            Err(error) => {
                return Err(SandboxUnavailable::new(
                    format!("read /proc/{pid}/stat: {error}"),
                    "",
                ));
            }
        };
        if state == 'Z' || state == 'X' {
            continue;
        }
        let cgroup = match fs::read(format!("/proc/{pid}/cgroup")) {
            Ok(cgroup) => cgroup,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(nix::libc::ESRCH) =>
            {
                continue;
            }
            Err(error) => {
                return Err(SandboxUnavailable::new(
                    format!("read /proc/{pid}/cgroup: {error}"),
                    "",
                ));
            }
        };
        let inside = cgroup.split(|byte| *byte == b'\n').any(|line| {
            let mut parts = line.splitn(3, |byte| *byte == b':');
            let Some(path) = parts.nth(2) else {
                return false;
            };
            path.split(|byte| *byte == b'/')
                .any(|part| part == unit.as_bytes())
        });
        if inside {
            found.push(pid);
        }
    }
    Ok(found)
}

fn send_sigkill(pid: u32) -> Result<(), SandboxUnavailable> {
    match kill(Pid::from_raw(pid as i32), Signal::SIGKILL) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(error) => Err(SandboxUnavailable::new(
            format!("kill {pid}: {error}"),
            "",
        )),
    }
}

fn kill_tree(root: u32) -> Result<(), SandboxUnavailable> {
    let mut children = descendants(root);
    children.reverse();
    let mut first_error = None;
    for child in children {
        if let Err(error) = send_sigkill(child) {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    if let Err(error) = send_sigkill(root) {
        if first_error.is_none() {
            first_error = Some(error);
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn kill_scope_blocking(unit: &str) -> Result<(), SandboxUnavailable> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let pids = live_scope_pids(unit)?;
        if pids.is_empty() {
            return Ok(());
        }
        for pid in pids {
            let _ = send_sigkill(pid);
        }
        if Instant::now() >= deadline {
            if live_scope_pids(unit)?.is_empty() {
                return Ok(());
            }
            return Err(SandboxUnavailable::new(
                format!("processes of {unit} still running"),
                "",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

async fn kill_scope_async(unit: &str) -> Result<(), SandboxUnavailable> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let pids = live_scope_pids(unit)?;
        if pids.is_empty() {
            return Ok(());
        }
        for pid in pids {
            let _ = send_sigkill(pid);
        }
        if Instant::now() >= deadline {
            if live_scope_pids(unit)?.is_empty() {
                return Ok(());
            }
            return Err(SandboxUnavailable::new(
                format!("processes of {unit} still running"),
                "",
            ));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn kill_tree_async(
    process: &mut tokio::process::Child,
) -> Result<(), SandboxUnavailable> {
    let mut kill_error = None;
    match process.id() {
        Some(pid) => {
            if let Err(error) = kill_tree(pid) {
                kill_error = Some(error);
            }
        }
        None => {
            if let Err(error) = process.start_kill() {
                kill_error = Some(SandboxUnavailable::new(error.to_string(), ""));
            }
        }
    }
    match tokio::time::timeout(Duration::from_secs(1), process.wait()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(SandboxUnavailable::new(error.to_string(), "")),
        Err(_) => {
            if let Err(error) = process.start_kill() {
                if kill_error.is_none() {
                    kill_error = Some(SandboxUnavailable::new(error.to_string(), ""));
                }
            }
            match tokio::time::timeout(Duration::from_secs(1), process.wait()).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(SandboxUnavailable::new(error.to_string(), "")),
                Err(_) => Err(kill_error.unwrap_or_else(|| {
                    SandboxUnavailable::new("process of the sandbox was not reaped", "")
                })),
            }
        }
    }
}

pub async fn stop(
    unit: &str,
    process: &mut tokio::process::Child,
) -> Result<(), SandboxUnavailable> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let retry_end = Instant::now() + Duration::from_millis(500);
    let mut killed = false;
    loop {
        let left = retry_end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match systemctl_with_timeout(
            &["kill", "--signal=SIGKILL", unit],
            left.min(Duration::from_millis(500)),
        )
        .await
        {
            Ok(0) => {
                killed = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
        if matches!(process.try_wait(), Ok(Some(_))) {
            break;
        }
        if Instant::now() >= retry_end {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut reaped = matches!(process.try_wait(), Ok(Some(_)));
    let mut reap_error: Option<SandboxUnavailable> = None;
    if !reaped && killed {
        match tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            process.wait(),
        )
        .await
        {
            Ok(Ok(_)) => reaped = true,
            Ok(Err(error)) => {
                reap_error = Some(SandboxUnavailable::new(error.to_string(), ""));
            }
            Err(_) => {}
        }
    }
    if !reaped {
        match kill_tree_async(process).await {
            Ok(()) => reaped = true,
            Err(error) => {
                if reap_error.is_none() {
                    reap_error = Some(error);
                }
            }
        }
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let stop_limit = if remaining.is_zero() {
        Duration::from_millis(100)
    } else {
        remaining.min(Duration::from_secs(1))
    };
    let _ = systemctl_with_timeout(&["stop", unit], stop_limit).await;
    if let Err(error) = kill_scope_async(unit).await {
        return Err(error);
    }
    if !reaped {
        return Err(reap_error.unwrap_or_else(|| {
            SandboxUnavailable::new(format!("process of {unit} was not reaped"), "")
        }));
    }
    Ok(())
}

/// The hard part of the kill switch: end every sandbox of this installation.
pub async fn kill_all(slice_: &str) -> Result<(), SandboxUnavailable> {
    let _ = systemctl(&["kill", "--signal=SIGKILL", slice_]).await;
    let _ = systemctl_with_timeout(&["stop", slice_], Duration::from_secs(10)).await;
    let state = show_property(slice_, "ActiveState").await?;
    if matches!(state.as_str(), "inactive" | "failed" | "not-found") {
        Ok(())
    } else {
        Err(SandboxUnavailable::new(
            format!("slice {slice_} is still {state}"),
            "",
        ))
    }
}
