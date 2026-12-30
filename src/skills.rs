//! Python module: `skills.py`.
//!
//! Bundled agent skills: discovered from `skills/<id>/SKILL.md` and exposed to every spawned agent.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::compat;
use crate::security::reading::{
    Reader, open_child_dir, open_regular_in, open_root_dir, read_entries,
};

/// Read-only mount point inside OpenCode sandboxes.
pub const INSIDE: &str = "/etc/opencode/skills";
/// Virtual path prefix in `need_files` for agents consulted in writing.
pub const PREFIX: &str = "/skills/";
const SKIP_LISTED: &[&str] = &["SKILL.md", "LICENSE", "LICENSE.md"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

impl Skill {
    pub fn entry(&self) -> String {
        format!("{PREFIX}{}/SKILL.md", self.id)
    }
}

/// Read top-level string fields from YAML frontmatter (`--- ... ---`), including block scalars (`>` and `|`).
pub fn frontmatter(text: &str) -> HashMap<String, String> {
    let lines = compat::splitlines(text);
    let mut fields = HashMap::new();
    if lines.is_empty() || lines[0].trim() != "---" {
        return fields;
    }
    let mut i = 1;
    while i < lines.len() {
        let line = lines[i];
        if matches!(line.trim(), "---" | "...") {
            break;
        }
        i += 1;
        if line.is_empty()
            || line.chars().next().is_some_and(char::is_whitespace)
            || !line.contains(':')
        {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = rest.trim();
        if key.is_empty() {
            continue;
        }
        if matches!(value, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
            let mut block: Vec<String> = Vec::new();
            while i < lines.len() {
                let next = lines[i];
                if matches!(next.trim(), "---" | "...")
                    || (!next.is_empty() && !next.chars().next().unwrap().is_whitespace())
                {
                    break;
                }
                block.push(next.trim().to_string());
                i += 1;
            }
            let joiner = if value.starts_with('|') { "\n" } else { " " };
            let joined = block
                .iter()
                .filter(|part| !part.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(joiner);
            fields.insert(key.to_string(), joined.trim().to_string());
        } else if value.chars().count() >= 2
            && value.chars().next() == value.chars().last()
            && matches!(value.chars().next(), Some('\'') | Some('"'))
        {
            let inner: String = value
                .chars()
                .skip(1)
                .take(value.chars().count() - 2)
                .collect();
            fields.insert(key.to_string(), inner);
        } else if !value.is_empty() {
            fields.insert(key.to_string(), value.to_string());
        }
    }
    fields
}

/// All valid bundled skills in `folder`, sorted by id. Missing folders yield nothing; symlinks are ignored.
pub fn discover<R: AsRef<Path>>(folder: R) -> io::Result<Vec<Skill>> {
    let folder = folder.as_ref();
    if !folder.is_dir() {
        return Ok(Vec::new());
    }
    let root_path = fs::canonicalize(folder)?;
    let root = open_root_dir(&root_path)?;
    let entries = read_entries(root.as_fd())?;
    let mut ids: Vec<String> = entries
        .into_iter()
        .filter(|entry| entry.is_dir && !entry.name.starts_with('.'))
        .map(|entry| entry.name)
        .collect();
    ids.sort();
    let mut found = Vec::new();
    for id in ids {
        let skill_dir = match open_child_dir(root.as_fd(), &id) {
            Ok(skill_dir) => skill_dir,
            Err(error) if is_missing_entry(&error) || error.kind() == io::ErrorKind::PermissionDenied => {
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut file = match open_regular_in(skill_dir.as_fd(), "SKILL.md") {
            Ok(file) => file,
            Err(error) if is_missing_entry(&error) => continue,
            Err(error) => return Err(error),
        };
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        let text = String::from_utf8_lossy(&data);
        let fm = frontmatter(&text);
        let name = normalize(fm.get("name").map(String::as_str).unwrap_or(""));
        let name = if name.is_empty() { id.clone() } else { name };
        let description = normalize(fm.get("description").map(String::as_str).unwrap_or(""));
        found.push(Skill {
            id: id.clone(),
            name,
            description,
            path: folder.join(&id),
        });
    }
    Ok(found)
}

fn is_missing_entry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
    ) || matches!(
        error.raw_os_error(),
        Some(code)
            if code == nix::libc::ENOENT
                || code == nix::libc::ELOOP
                || code == nix::libc::ENOTDIR
    )
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Compact skill index for agents consulted in writing, so they load full skills only when appropriate.
pub fn catalog<S: AsRef<[Skill]>>(skills: S) -> String {
    let skills = skills.as_ref();
    if skills.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "Available skills (if a skill applies to this task, load it by adding its path to `need_files`; you may also request supporting files under `/skills/<id>/...`):".to_string(),
    ];
    for skill in skills {
        let about = if skill.description.is_empty() {
            String::new()
        } else {
            format!(": {}", skill.description)
        };
        lines.push(format!("- {} (`{}`){about}", skill.name, skill.entry()));
    }
    lines.join("\n")
}

pub fn is_skill_path(path: &str) -> bool {
    let cleaned = path.trim();
    cleaned == PREFIX.trim_end_matches('/') || cleaned.starts_with(PREFIX)
}

fn supporting_files(skill: &Skill) -> Vec<String> {
    let mut files = Vec::new();
    if let Ok(root) = open_root_dir(&skill.path) {
        walk_supporting(root, &skill.id, &mut files);
    }
    files
}

fn walk_supporting(root: OwnedFd, id: &str, files: &mut Vec<String>) {
    let mut stack: Vec<(OwnedFd, String, Vec<String>)> = Vec::new();
    if let Some(frame) = supporting_frame(root, id, "", files) {
        stack.push(frame);
    }
    while let Some(mut frame) = stack.pop() {
        let Some(dir) = frame.2.pop() else {
            continue;
        };
        let child_relative = if frame.1.is_empty() {
            dir.clone()
        } else {
            format!("{}/{dir}", frame.1)
        };
        let Ok(child) = open_child_dir(frame.0.as_fd(), &dir) else {
            stack.push(frame);
            continue;
        };
        stack.push(frame);
        if let Some(child_frame) = supporting_frame(child, id, &child_relative, files) {
            stack.push(child_frame);
        }
    }
}

fn supporting_frame(
    fd: OwnedFd,
    id: &str,
    relative: &str,
    files: &mut Vec<String>,
) -> Option<(OwnedFd, String, Vec<String>)> {
    let entries = read_entries(fd.as_fd()).ok()?;
    let mut dirs: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        if entry.is_dir {
            dirs.push(entry.name);
        } else {
            names.push(entry.name);
        }
    }
    dirs.retain(|name| !name.starts_with('.'));
    dirs.sort();
    dirs.reverse();
    names.sort();
    for name in names {
        if name.starts_with('.') {
            continue;
        }
        let rel = if relative.is_empty() {
            name
        } else {
            format!("{relative}/{name}")
        };
        if SKIP_LISTED.contains(&rel.as_str()) {
            continue;
        }
        files.push(format!("{PREFIX}{id}/{rel}"));
    }
    Some((fd, relative.to_string(), dirs))
}

/// Quotes files from the trusted bundled `skills/` folder on demand for agents consulted in writing.
pub struct SkillReader {
    reader: Reader,
    by_id: HashMap<String, Skill>,
    listed: HashSet<String>,
}

impl SkillReader {
    pub fn new<R: AsRef<Path>, S: AsRef<[Skill]>>(root: R, skills: S, budget: usize) -> Self {
        let by_id = skills
            .as_ref()
            .iter()
            .map(|skill| (skill.id.clone(), skill.clone()))
            .collect();
        SkillReader {
            reader: Reader::new(root.as_ref(), budget, PREFIX),
            by_id,
            listed: HashSet::new(),
        }
    }

    pub fn owns(path: &str) -> bool {
        is_skill_path(path)
    }

    pub fn left(&self) -> usize {
        self.reader.left
    }

    pub fn quote<S, I>(&mut self, paths: I, budget: Option<usize>) -> String
    where
        S: AsRef<str>,
        I: IntoIterator<Item = S>,
    {
        if let Some(budget) = budget {
            self.reader.left = self.reader.left.min(budget);
        }
        let mut mapped: Vec<String> = Vec::new();
        let mut opened: Vec<Skill> = Vec::new();
        for raw in paths {
            let raw = raw.as_ref();
            let stripped = raw.trim();
            let rel = if let Some(rest) = stripped.strip_prefix(PREFIX) {
                rest
            } else {
                ""
            };
            let bare = rel.trim_matches('/');
            let rel = if self.by_id.contains_key(bare) {
                format!("{bare}/SKILL.md")
            } else {
                rel.to_string()
            };
            mapped.push(rel.clone());
            let parts: Vec<&str> = rel
                .split('/')
                .filter(|part| !part.is_empty() && *part != ".")
                .collect();
            if parts.len() == 2 && parts[1] == "SKILL.md" {
                if let Some(skill) = self.by_id.get(parts[0]) {
                    opened.push(skill.clone());
                }
            }
        }
        let quoted = self.reader.quote(&mapped);
        let mut extras: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for skill in opened {
            if !seen.insert(skill.id.clone())
                || self.listed.contains(&skill.id)
                || !quoted.contains(&format!("File {}:\n", skill.entry()))
            {
                continue;
            }
            self.listed.insert(skill.id.clone());
            let files = supporting_files(&skill);
            if !files.is_empty() {
                let lines = files
                    .iter()
                    .map(|file| format!("- {file}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                extras.push(format!(
                    "Supporting files for {}:\n{lines}",
                    skill.name
                ));
            }
        }
        let mut parts: Vec<String> = Vec::new();
        if !quoted.is_empty() {
            parts.push(quoted);
        }
        for extra in extras {
            if !extra.is_empty() {
                parts.push(extra);
            }
        }
        parts.join("\n\n")
    }
}

/// Port used by the OpenCode provider through the broker.
pub const PORT: u16 = 8099;

/// Port of the OpenCode config builder from `adapters/opencode.py`.
/// Mounted at /etc/opencode, which takes precedence over anything the repository contains.
pub fn opencode_config<S: AsRef<str>, R: AsRef<str>>(
    model: &str,
    writable: bool,
    skills: &[S],
    readable: &[R],
) -> Value {
    let mut permission = Map::new();
    permission.insert("*".to_string(), json!("allow"));
    for name in [
        "webfetch",
        "websearch",
        "codesearch",
        "task",
        "subagent",
        "question",
        "skill",
        "external_directory",
    ] {
        permission.insert(name.to_string(), json!("deny"));
    }
    let skills: Vec<String> = skills
        .iter()
        .map(|skill| skill.as_ref().to_string())
        .collect();
    if !skills.is_empty() {
        let mut skill_permission = Map::new();
        skill_permission.insert("*".to_string(), json!("deny"));
        for skill in &skills {
            skill_permission.insert(skill.clone(), json!("allow"));
        }
        permission.insert("skill".to_string(), Value::Object(skill_permission));
        let mut external = Map::new();
        external.insert("*".to_string(), json!("deny"));
        let folders = std::iter::once(INSIDE.to_string()).chain(
            readable
                .iter()
                .map(|folder| folder.as_ref().to_string()),
        );
        for folder in folders {
            for stars in ["*", "**"] {
                external.insert(format!("{folder}/{stars}"), json!("allow"));
            }
        }
        permission.insert("external_directory".to_string(), Value::Object(external));
    }
    if !writable {
        permission.insert("edit".to_string(), json!("deny"));
    }

    let mut options = Map::new();
    options.insert(
        "baseURL".to_string(),
        json!(format!("http://127.0.0.1:{PORT}/v1")),
    );
    options.insert("apiKey".to_string(), json!("none"));

    let mut limit = Map::new();
    limit.insert("context".to_string(), json!(200_000));
    limit.insert("output".to_string(), json!(32_000));

    let mut model_entry = Map::new();
    model_entry.insert("name".to_string(), json!(model));
    model_entry.insert("tool_call".to_string(), json!(true));
    model_entry.insert("reasoning".to_string(), json!(true));
    model_entry.insert("limit".to_string(), Value::Object(limit));

    let mut models = Map::new();
    models.insert(model.to_string(), Value::Object(model_entry));

    let mut provider_entry = Map::new();
    provider_entry.insert("npm".to_string(), json!("@ai-sdk/openai-compatible"));
    provider_entry.insert("name".to_string(), json!("AI-Council"));
    provider_entry.insert("options".to_string(), Value::Object(options));
    provider_entry.insert("models".to_string(), Value::Object(models));

    let mut provider = Map::new();
    provider.insert("council".to_string(), Value::Object(provider_entry));

    let mut agent_entry = Map::new();
    agent_entry.insert("mode".to_string(), json!("primary"));
    let named_model = format!("council/{model}");
    agent_entry.insert("model".to_string(), json!(named_model));
    agent_entry.insert("permission".to_string(), Value::Object(permission));

    let mut agent = Map::new();
    agent.insert("council".to_string(), Value::Object(agent_entry));

    let mut config = Map::new();
    config.insert(
        "$schema".to_string(),
        json!("https://opencode.ai/config.json"),
    );
    config.insert("share".to_string(), json!("disabled"));
    config.insert("autoupdate".to_string(), json!(false));
    config.insert("provider".to_string(), Value::Object(provider));
    config.insert("model".to_string(), json!(named_model));
    config.insert("small_model".to_string(), json!(named_model));
    config.insert("agent".to_string(), Value::Object(agent));
    Value::Object(config)
}
