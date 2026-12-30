//! Python module: `security/tools.py`.
//!
//! Which folders of this computer a job may show its sandboxes, read-only, as tools (a virtualenv, a toolchain).

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::compat;

/// Relative to the home folder. A tool folder may neither be, contain, nor lie inside one of these.
pub const PRIVATE: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config",
    ".secrets",
    ".password-store",
    ".netrc",
    ".git-credentials",
    ".gitconfig",
    ".npmrc",
    ".pypirc",
    ".claude",
    ".claude.json",
    ".codex",
    ".gemini",
    ".agents",
    ".opencode",
    ".mozilla",
    ".thunderbird",
    ".pki",
    ".bash_history",
    ".local/share/keyrings",
    ".local/share/opencode",
    ".local/state",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".m2/settings.xml",
    ".gradle/gradle.properties",
];

pub const SYSTEM: &[&str] = &[
    "/etc", "/var", "/run", "/proc", "/sys", "/dev", "/boot", "/root", "/tmp",
];

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ToolsRefused(pub String);

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

fn expanduser(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if text == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = text.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    } else if let Some(rest) = text.strip_prefix('~') {
        let (name, tail) = match rest.split_once('/') {
            Some((name, tail)) => (name, Some(tail)),
            None => (rest, None),
        };
        if !name.is_empty() {
            if let Ok(Some(user)) = nix::unistd::User::from_name(name) {
                return match tail {
                    Some(tail) => user.dir.join(tail),
                    None => user.dir,
                };
            }
        }
    }
    path.to_path_buf()
}

fn path_home() -> PathBuf {
    expanduser(Path::new("~"))
}

fn resolve_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(found) = fs::canonicalize(&absolute) {
        return found;
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                match fs::canonicalize(&candidate) {
                    Ok(found) => resolved = found,
                    Err(_) => resolved.push(part),
                }
            }
        }
    }
    if resolved.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        resolved
    }
}

/// The real path of a folder that may be shown to sandboxes, or [`ToolsRefused`].
pub fn check_tools(
    path: impl AsRef<Path>,
    home: Option<&Path>,
) -> Result<PathBuf, ToolsRefused> {
    let path = path.as_ref();
    let home_base = home
        .map(Path::to_path_buf)
        .unwrap_or_else(path_home);
    let home = resolve_path(&home_base);
    let real = resolve_path(&expanduser(path));
    if !real.is_dir() {
        return Err(ToolsRefused(format!("{} is not a folder", path.display())));
    }
    let mut private: Vec<PathBuf> = PRIVATE.iter().map(|name| home.join(name)).collect();
    for name in SYSTEM {
        let system = PathBuf::from(name);
        if !home.starts_with(&system) {
            private.push(system);
        }
    }
    for folder in private {
        if real.starts_with(&folder) || folder.starts_with(&real) {
            return Err(ToolsRefused(format!(
                "{} may hold credentials or private data ({}); name a more specific folder",
                real.display(),
                folder.display()
            )));
        }
    }
    Ok(real)
}

/// Compilers and package managers that the person installed in the home folder, where a sandbox does not see them:
/// the Rust that the project in `source` asks for or else the usual one, Haskell from ghcup, and uv for Python. Of uv,
/// only the program itself, not the folder in which it lies.
pub fn toolchains(source: impl AsRef<Path>, home: Option<&Path>) -> Vec<PathBuf> {
    let source = source.as_ref();
    let home_buf = home.map(Path::to_path_buf).unwrap_or_else(path_home);
    let home = home_buf.as_path();
    let mut found = Vec::new();
    if let Some(rust) = rust(source, &home.join(".rustup")) {
        found.push(rust);
    }
    let ghcup = home.join(".ghcup");
    if ghcup.join("bin").is_dir() {
        found.push(ghcup);
    }
    let uv = home.join(".local").join("bin").join("uv");
    if uv.is_file()
        && !fs::symlink_metadata(&uv)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false)
    {
        found.push(uv);
    }
    found
}

fn value_text(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Integer(number) => number.to_string(),
        toml::Value::Float(number) => {
            let text = number.to_string();
            if text.contains(['.', 'e', 'E']) {
                text
            } else {
                format!("{text}.0")
            }
        }
        toml::Value::Boolean(value) => {
            if *value {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        toml::Value::Datetime(value) => value.to_string(),
        toml::Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|item| match item {
                    toml::Value::String(text) => compat::repr_str(text),
                    other => value_text(other),
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
        toml::Value::Table(table) => format!(
            "{{{}}}",
            table
                .iter()
                .map(|(key, item)| {
                    let rendered = match item {
                        toml::Value::String(text) => compat::repr_str(text),
                        other => value_text(other),
                    };
                    format!("{}: {rendered}", compat::repr_str(key))
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn rust(source: &Path, rustup: &Path) -> Option<PathBuf> {
    let mut names: Vec<String> = Vec::new();
    let files: Vec<(PathBuf, Vec<&str>)> = vec![
        (
            source.join("rust-toolchain.toml"),
            vec!["toolchain", "channel"],
        ),
        (source.join("rust-toolchain"), vec!["toolchain", "channel"]),
        (rustup.join("settings.toml"), vec!["default_toolchain"]),
    ];
    for (file, keys) in files {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        if !text.contains('=') {
            names.push(text.trim().to_string());
            continue;
        }
        let Ok(parsed) = toml::from_str::<toml::Value>(&text) else {
            continue;
        };
        let mut current = &parsed;
        let mut found = true;
        for key in keys {
            match current.get(key) {
                Some(next) => current = next,
                None => {
                    found = false;
                    break;
                }
            }
        }
        if found {
            names.push(value_text(current));
        }
    }
    let mut there: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(rustup.join("toolchains")) {
        for entry in entries.flatten() {
            let folder = entry.path();
            if !folder.is_dir() {
                continue;
            }
            let Ok(children) = fs::read_dir(folder.join("bin")) else {
                continue;
            };
            for child in children.flatten() {
                if child.file_name().as_os_str() == "cargo" {
                    there.push(child.path());
                }
            }
        }
    }
    there.sort();
    let folders: Vec<PathBuf> = there
        .into_iter()
        .filter_map(|cargo| Some(cargo.parent()?.parent()?.to_path_buf()))
        .collect();
    for name in &names {
        if name.is_empty() {
            continue;
        }
        let prefix = format!("{name}-");
        for folder in &folders {
            let Some(folder_name) = folder.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if folder_name == name || folder_name.starts_with(&prefix) {
                return Some(folder.clone());
            }
        }
    }
    None
}

/// Folders to put in front of PATH. Of a tool that is a single program, its folder, which holds nothing else in a
/// sandbox.
pub fn search_path<T, I>(tools: I) -> Vec<String>
where
    T: AsRef<str>,
    I: IntoIterator<Item = T>,
{
    let mut paths: Vec<String> = Vec::new();
    for tool in tools {
        let tool = tool.as_ref();
        let path = if Path::new(tool).join("bin").is_dir() {
            format!("{tool}/bin")
        } else if Path::new(tool).is_file() {
            match Path::new(tool).parent() {
                Some(parent) if !parent.as_os_str().is_empty() => {
                    parent.to_string_lossy().into_owned()
                }
                _ => ".".to_string(),
            }
        } else {
            tool.to_string()
        };
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}
