//! Python module: `benchmark/tasks.py`.
//!
//! The tasks of the benchmark, see benchmark/README.md.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{Author, parse};
use crate::workspace::git;

const KINDS: &[&str] = &["feature", "fix", "refactor", "tests", "performance", "security"];
const DIFFICULTIES: &[&str] = &["easy", "medium", "hard"];

fn deserialize_kind<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if !KINDS.contains(&value.as_str()) {
        return Err(de::Error::custom(
            "Input should be 'feature', 'fix', 'refactor', 'tests', 'performance' or 'security'",
        ));
    }
    Ok(value)
}

fn deserialize_difficulty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if !DIFFICULTIES.contains(&value.as_str()) {
        return Err(de::Error::custom(
            "Input should be 'easy', 'medium' or 'hard'",
        ));
    }
    Ok(value)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchTask {
    /// of its folder
    pub name: String,
    pub folder: PathBuf,
    pub title: String,
    #[serde(deserialize_with = "deserialize_kind")]
    pub kind: String,
    #[serde(deserialize_with = "deserialize_difficulty")]
    pub difficulty: String,
    pub objective: String,
    pub specification: String,
    pub paths: Vec<String>,
    pub check: String,
}

/// The tasks in `folder`, or only those with these names, always sorted by name. Folders without a `task.toml` are
/// no tasks. ValueError with the names, if some of `names` do not exist or a `task.toml` cannot be used.
pub fn load(folder: &Path, names: Option<&[&str]>) -> Result<Vec<BenchTask>, String> {
    let wanted: BTreeSet<&str> = match names {
        Some(names) => names.iter().copied().collect(),
        None => BTreeSet::new(),
    };
    let mut entries: Vec<PathBuf> = fs::read_dir(folder)
        .map_err(|error| error.to_string())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|error| error.to_string())?;
    entries.sort();
    let mut found = Vec::new();
    for path in entries {
        let manifest = path.join("task.toml");
        if !manifest.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !wanted.is_empty() && !wanted.contains(name.as_str()) {
            continue;
        }
        found.push(task(&path, &manifest)?);
    }
    let present: BTreeSet<&str> = found.iter().map(|task| task.name.as_str()).collect();
    let missing: Vec<&str> = wanted.difference(&present).copied().collect();
    if !missing.is_empty() {
        return Err(format!("unknown tasks: {}", missing.join(", ")));
    }
    Ok(found)
}

fn task(folder: &Path, manifest: &Path) -> Result<BenchTask, String> {
    let name = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let result = (|| -> Result<BenchTask, String> {
        let text = fs::read_to_string(manifest).map_err(|error| error.to_string())?;
        let about: Value = toml::from_str(&text).map_err(|error| error.to_string())?;
        let Value::Object(mut map) = about else {
            return Err("expected a table".to_string());
        };
        map.insert("name".to_string(), Value::String(name.clone()));
        map.insert(
            "folder".to_string(),
            Value::String(folder.to_string_lossy().into_owned()),
        );
        let mut task: BenchTask = parse(Value::Object(map)).map_err(|error| error.to_string())?;
        task.folder = folder.to_path_buf();
        Ok(task)
    })();
    result.map_err(|error| format!("task {name} in {}: {error}", folder.display()))
}

/// The content of all files below `tree` by their path with "/", sorted. Left out are folders that start with "."
/// or are called `__pycache__`, symbolic links, and files that are not UTF-8.
pub fn text_files(tree: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    collect_text_files(tree, tree, &mut found)?;
    Ok(found)
}

fn collect_text_files(
    tree: &Path,
    folder: &Path,
    found: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    let mut entries: Vec<PathBuf> = fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    for path in entries {
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        let relative = path.strip_prefix(tree).unwrap_or(&path);
        if metadata.is_dir() {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.starts_with('.') || name == "__pycache__" {
                continue;
            }
            collect_text_files(tree, &path, found)?;
        } else if metadata.is_file() {
            let bytes = fs::read(&path)?;
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            let key = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            found.insert(key, text);
        }
    }
    Ok(())
}

/// Make a git repository in the new folder `folder` with the files of `repo/` in a single commit on `main`, and
/// return `folder`. It works without any git configuration of the person, and does not use it.
pub async fn project(task: &BenchTask, folder: &Path) -> io::Result<PathBuf> {
    if folder.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("File exists: '{}'", folder.display()),
        ));
    }
    let source = task.folder.join("repo");
    let source_metadata = fs::metadata(&source)?;
    if !source_metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Not a directory: '{}'", source.display()),
        ));
    }
    fs::create_dir_all(folder)?;
    copy_contents(&source, folder)?;
    let author = Author {
        name: "Benchmark".to_string(),
        email: "benchmark@ai-council.invalid".to_string(),
    };
    let author = Some(&author);
    let git_error = |error: crate::workspace::GitError| io::Error::other(error);
    git(&["init", "-q", "-b", "main"], folder, None, author)
        .await
        .map_err(git_error)?;
    git(
        &["config", "user.name", "Benchmark"],
        folder,
        None,
        author,
    )
    .await
    .map_err(git_error)?;
    git(
        &["config", "user.email", "benchmark@ai-council.invalid"],
        folder,
        None,
        author,
    )
    .await
    .map_err(git_error)?;
    git(&["add", "-A"], folder, None, author)
        .await
        .map_err(git_error)?;
    git(
        &["commit", "-q", "-m", "chore: start"],
        folder,
        None,
        author,
    )
    .await
    .map_err(git_error)?;
    Ok(folder.to_path_buf())
}

fn copy_contents(source: &Path, destination: &Path) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let metadata = fs::metadata(&from)?;
        if metadata.is_dir() {
            fs::create_dir_all(&to)?;
            copy_contents(&from, &to)?;
        } else if metadata.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
