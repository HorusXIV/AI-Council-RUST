//! Python module: `cli/doctor.py`.
//!
//! Checks whether this computer can run the office. Never asks a model anything.

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::adapters::base::Adapter;
use crate::adapters::opencode::find_opencode;
use crate::adapters::written::{WrittenAdapter, WrittenOptions, supported};
use crate::config::Settings;
use crate::db::{Database, DbError};
use crate::github::GitHub;
use crate::orchestrator::office::wake;
use crate::orchestrator::resources::pressure;
use crate::security::sandbox::{self, Sandbox};
use crate::skills::discover as discover_skills;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DoctorError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

fn path_home() -> PathBuf {
    home_dir().unwrap_or_default()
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

fn which(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for folder in env::split_paths(&path) {
        let candidate = if folder.as_os_str().is_empty() {
            PathBuf::from(".").join(program)
        } else {
            folder.join(program)
        };
        if let Ok(meta) = fs::metadata(&candidate) {
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return Some(candidate);
            }
        }
    }
    None
}

/// Not only whether the tools exist, but whether they really isolate on this system.
async fn isolation(settings: &Settings) -> Result<Check, DoctorError> {
    let script = format!(
        "test ! -e {} || echo 'the home folder is visible'; touch /work/x 2>/dev/null && echo 'a read-only workspace is writable'; test \"$(grep -c : /proc/net/dev)\" = 1 || echo 'there is a network device'; echo end",
        path_home().display()
    );
    let folder = tempfile::Builder::new().tempdir_in(settings.root.join("state"))?;
    let box_ = Sandbox::new(folder.path());
    let command = vec!["bash".to_string(), "-c".to_string(), script];
    let done = match sandbox::run(
        &box_,
        &command,
        30.0,
        &settings.slice,
        None,
        CancellationToken::new(),
    )
    .await
    {
        Ok(done) => done,
        Err(error) => {
            return Ok(Check {
                name: "sandbox".to_string(),
                ok: false,
                detail: error.to_string(),
            });
        }
    };
    let text = done.output.trim();
    let ok = text == "end";
    Ok(Check {
        name: "sandbox".to_string(),
        ok,
        detail: if ok {
            "isolates files and network".to_string()
        } else {
            text.to_string()
        },
    })
}

async fn github() -> Check {
    match GitHub::default().login().await {
        Ok(name) => Check {
            name: "GitHub".to_string(),
            ok: true,
            detail: format!("logged in as {name}"),
        },
        Err(error) => Check {
            name: "GitHub".to_string(),
            ok: false,
            detail: format!("{error}; only `run --github` needs it"),
        },
    }
}

pub async fn examine(settings: &Settings, db: &Database) -> Result<Vec<Check>, DoctorError> {
    let mut found = vec![isolation(settings).await?];
    let binary = find_opencode();
    found.push(Check {
        name: "OpenCode".to_string(),
        ok: binary.is_some(),
        detail: binary
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "not installed".to_string()),
    });
    let skills = discover_skills(settings.skills())?;
    let skills_detail = if skills.is_empty() {
        format!("none in {}", settings.skills().display())
    } else {
        let ids = skills
            .iter()
            .map(|skill| skill.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!("{} ({ids})", skills.len())
    };
    found.push(Check {
        name: "skills".to_string(),
        ok: true,
        detail: skills_detail,
    });
    for (name, provider) in settings.providers.iter() {
        if provider.enabled {
            if let Some(program) = supported(&provider.kind) {
                let adapter = WrittenAdapter::new(
                    Rc::new(settings.clone()),
                    provider.clone(),
                    program.clone(),
                    WrittenOptions::default(),
                );
                let problems = Adapter::problems(&adapter).await;
                let detail = if problems.is_empty() {
                    match program.find() {
                        Some(path) => format!("{}, consulted in writing", path.display()),
                        None => "None, consulted in writing".to_string(),
                    }
                } else {
                    problems.join("; ")
                };
                found.push(Check {
                    name: name.clone(),
                    ok: problems.is_empty(),
                    detail,
                });
            }
        }
        let Some(api_key_file) = provider
            .api_key_file
            .as_deref()
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let path = expanduser(Path::new(api_key_file));
        if !path.is_file() {
            found.push(Check {
                name: format!("{name} key"),
                ok: false,
                detail: format!("{} does not exist", path.display()),
            });
            continue;
        }
        let private = fs::metadata(&path)?.mode() & 0o077 == 0;
        let detail = if private {
            path.display().to_string()
        } else {
            format!("other users may read it; run: chmod 600 {}", path.display())
        };
        found.push(Check {
            name: format!("{name} key"),
            ok: private,
            detail,
        });
    }
    if settings.github.enabled || which("gh").is_some() {
        found.push(github().await);
    }
    let integrity: Option<String> = db.value("PRAGMA quick_check", &[])?;
    let integrity = integrity.unwrap_or_default();
    found.push(Check {
        name: "database".to_string(),
        ok: integrity == "ok",
        detail: format!("{}: {integrity}", settings.database().display()),
    });
    let tight = pressure(&settings.concurrency, &settings.root)?;
    found.push(Check {
        name: "resources".to_string(),
        ok: tight.is_none(),
        detail: tight.unwrap_or_else(|| "enough CPU, memory and disk space".to_string()),
    });
    let parallel = format!(
        "{} requests at once, more while the tokens per second hold up",
        settings.concurrency.requests
    );
    found.push(Check {
        name: "inference".to_string(),
        ok: true,
        detail: parallel,
    });
    found.push(Check {
        name: "office".to_string(),
        ok: true,
        detail: if wake(settings) { "open" } else { "closed" }.to_string(),
    });
    Ok(found)
}
