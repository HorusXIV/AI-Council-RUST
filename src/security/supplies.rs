//! Python module: `security/supplies.py`.
//!
//! Runs sandboxes in which package managers find what they need: the way to the registries, and for Haskell the list of
//! all packages.

use std::fs;
use std::future::Future;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::config::{OrderedMap, Settings};
use crate::models;
use crate::security::cache::Transport;
use crate::security::packages::{Packages, PackagesError, Way};
use crate::security::sandbox::{self, Completed, HOME, Limits, Sandbox, SandboxUnavailable};
use crate::security::tools::search_path;

pub const LIST: &str = ".cache/cabal/packages";
pub static LIST_LIMITS: LazyLock<Limits> = LazyLock::new(|| Limits {
    file_mb: 4096,
    ..Limits::default()
});
pub const LIST_AGE: i64 = 7 * 86400;
// For a minute, Hackage can deliver a new signature with old files, or the other way round.
pub const LIST_PAUSES: [f64; 2] = [20.0, 70.0];

/// The pause before the list is tried again, `asyncio.sleep` in Python.
pub type Sleep = Arc<dyn Fn(f64) -> Pin<Box<dyn Future<Output = ()>>>>;

#[derive(Debug, thiserror::Error)]
pub enum SuppliesError {
    #[error(transparent)]
    Packages(#[from] PackagesError),
    #[error(transparent)]
    Sandbox(#[from] SandboxUnavailable),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// One for the whole office. `transport` is for tests.
pub struct Supplies {
    slice: String,
    folder: PathBuf,
    sleep: Sleep,
    packages: Packages,
    listing: Mutex<()>,
}

impl Supplies {
    pub fn new(
        settings: &Settings,
        transport: Option<Rc<dyn Transport>>,
        sleep: Option<Sleep>,
    ) -> Self {
        let folder = settings.downloads();
        let packages = Packages::new(
            settings.packages.clone(),
            transport,
            Some(folder.join("files")),
        );
        let sleep = sleep.unwrap_or_else(|| {
            Arc::new(|seconds: f64| -> Pin<Box<dyn Future<Output = ()>>> {
                Box::pin(tokio::time::sleep(Duration::from_secs_f64(seconds)))
            })
        });
        Self {
            slice: settings.slice.clone(),
            folder,
            sleep,
            packages,
            listing: Mutex::new(()),
        }
    }

    /// Like `sandbox.run`, and `Completed.unreachable` names the registries that did not answer.
    pub async fn run(
        &self,
        box_: Sandbox,
        command: &[String],
        timeout: f64,
        log: Option<&Path>,
        cancel: CancellationToken,
    ) -> Result<Completed, SuppliesError> {
        let way = self.packages.way().await?;
        let mut box_ = box_;
        if let Some(folder) = way.folder.clone() {
            box_.packages = Some(folder);
            box_.layers = self.haskell(&way, &box_, cancel.clone()).await?;
        }
        let mut done = sandbox::run(&box_, command, timeout, &self.slice, log, cancel).await?;
        let mut unreachable: Vec<String> = way.unreachable().into_iter().collect();
        unreachable.sort();
        done.unreachable = unreachable;
        Ok(done)
    }

    /// Cabal does nothing without the list of all packages, which has more than 1 GB. So there is one for all
    /// sandboxes, and what a sandbox changes in it is gone afterwards. It is made anew after a week, in a sandbox in
    /// which nothing else runs, as soon as a Haskell project needs it.
    pub async fn haskell(
        &self,
        way: &Way,
        box_: &Sandbox,
        cancel: CancellationToken,
    ) -> Result<OrderedMap<PathBuf>, SuppliesError> {
        if path(&box_.tools, "cabal").is_none() {
            return Ok(OrderedMap::new());
        }
        let _listing = self.listing.lock().await;
        let mut there = self.list_folders()?;
        let old = match there.last() {
            None => true,
            Some(folder) => models::now() - folder_time(folder) as f64 > LIST_AGE as f64,
        };
        if old && is_haskell(&box_.workspace) {
            let mut new = self.list(way, &box_.tools, cancel.clone()).await?;
            let pauses: &[f64] = if there.is_empty() { &LIST_PAUSES } else { &[] };
            for pause in pauses {
                if new.is_some() {
                    break;
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = (self.sleep)(*pause) => {}
                }
                new = self.list(way, &box_.tools, cancel.clone()).await?;
            }
            if let Some(found) = new {
                there.push(found);
            }
            if there.len() > 2 {
                // A sandbox may still use the last one.
                let removed: Vec<PathBuf> = there[..there.len() - 2].to_vec();
                for folder in removed {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = fs::remove_dir_all(&folder);
                    })
                    .await;
                }
            }
        }
        let mut layers = OrderedMap::new();
        if let Some(last) = there.last() {
            layers.insert(format!("{HOME}/{LIST}"), last.clone());
        }
        Ok(layers)
    }

    async fn list(
        &self,
        way: &Way,
        tools: &[String],
        cancel: CancellationToken,
    ) -> Result<Option<PathBuf>, SuppliesError> {
        fs::create_dir_all(&self.folder)?;
        let temporary = tempfile::Builder::new()
            .prefix("new-")
            .tempdir_in(&self.folder)?;
        let name = temporary.path();
        let home = name.join("home");
        let work = name.join("work");
        fs::create_dir(&home)?;
        fs::create_dir(&work)?;
        let box_ = Sandbox {
            workspace: work,
            home: Some(home.clone()),
            tools: tools.to_vec(),
            packages: way.folder.clone(),
            limits: (*LIST_LIMITS).clone(),
            ..Default::default()
        };
        let command = vec!["cabal".to_string(), "update".to_string()];
        let done = sandbox::run(&box_, &command, 600.0, &self.slice, None, cancel).await?;
        if done.exit_code != 0 || !home.join(LIST).is_dir() {
            let tail = last_chars(&done.output, 300);
            log::warn!("the list of Haskell packages could not be loaded: {tail}");
            return Ok(None);
        }
        let target = self
            .folder
            .join(format!("haskell-{}", models::now() as i64));
        fs::rename(home.join(LIST), &target)?;
        Ok(Some(target))
    }

    fn list_folders(&self) -> io::Result<Vec<PathBuf>> {
        let mut there = Vec::new();
        let entries = match fs::read_dir(&self.folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(there),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(rest) = name.strip_prefix("haskell-") else {
                continue;
            };
            if rest
                .chars()
                .last()
                .is_some_and(|character| character.is_ascii_digit())
            {
                there.push(entry.path());
            }
        }
        there.sort();
        Ok(there)
    }
}

fn last_chars(text: &str, count: usize) -> String {
    let characters: Vec<char> = text.chars().collect();
    let start = characters.len().saturating_sub(count);
    characters[start..].iter().collect()
}

fn folder_time(folder: &Path) -> i64 {
    let name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    name.strip_prefix("haskell-")
        .unwrap_or(name)
        .parse::<i64>()
        .expect("the list folder is named haskell-<seconds>")
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn path(tools: &[String], program: &str) -> Option<String> {
    let mut parts = search_path(tools);
    parts.push("/usr/local/bin".to_string());
    parts.push("/usr/bin".to_string());
    let joined = parts.join(":");
    for folder in joined.split(':') {
        if folder.is_empty() {
            continue;
        }
        let candidate = Path::new(folder).join(program);
        if executable(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn is_haskell(workspace: &Path) -> bool {
    check_haskell(workspace).unwrap_or(false)
}

fn check_haskell(workspace: &Path) -> io::Result<bool> {
    let first = read_entries(workspace)?;
    if first
        .iter()
        .any(|(name, _)| name.ends_with(".cabal") || name == "cabal.project")
    {
        return Ok(true);
    }
    for (_, child) in &first {
        if !child.is_dir() {
            continue;
        }
        let second = read_entries(child)?;
        if second.iter().any(|(name, _)| name.ends_with(".cabal")) {
            return Ok(true);
        }
        for (_, deeper) in &second {
            if !deeper.is_dir() {
                continue;
            }
            let third = read_entries(deeper)?;
            if third.iter().any(|(name, _)| name.ends_with(".cabal")) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn read_entries(folder: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            entries.push((name.to_string(), entry.path()));
        }
    }
    Ok(entries)
}
