//! Python module: `skills.py`.
//!
//! Bundled agent skills: discovered from `skills/<id>/SKILL.md` and exposed to every spawned agent.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::compat;
use crate::security::reading::Reader;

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
pub fn discover<R: AsRef<Path>>(folder: R) -> Vec<Skill> {
    let folder = folder.as_ref();
    if !folder.is_dir() {
        return Vec::new();
    }
    let entries = fs::read_dir(folder).expect("read skills folder");
    let mut paths: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        paths.push((name, entry.path()));
    }
    paths.sort_by(|left, right| left.0.cmp(&right.0));
    let mut found = Vec::new();
    for (id, path) in paths {
        if id.starts_with('.') {
            continue;
        }
        let is_link = fs::symlink_metadata(&path)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        let is_dir = fs::metadata(&path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false);
        if is_link || !is_dir {
            continue;
        }
        let skill_file = path.join("SKILL.md");
        let skill_is_link = fs::symlink_metadata(&skill_file)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        let skill_is_file = fs::metadata(&skill_file)
            .map(|meta| meta.is_file())
            .unwrap_or(false);
        if skill_is_link || !skill_is_file {
            continue;
        }
        let data = fs::read(&skill_file).expect("read SKILL.md");
        let text = String::from_utf8_lossy(&data);
        let fm = frontmatter(&text);
        let name = normalize(fm.get("name").map(String::as_str).unwrap_or(""));
        let name = if name.is_empty() { id.clone() } else { name };
        let description = normalize(fm.get("description").map(String::as_str).unwrap_or(""));
        found.push(Skill {
            id,
            name,
            description,
            path,
        });
    }
    found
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
    walk_supporting(&skill.path, &skill.id, "", &mut files);
    files
}

fn walk_supporting(base: &Path, id: &str, relative: &str, files: &mut Vec<String>) {
    let folder = if relative.is_empty() {
        base.to_path_buf()
    } else {
        base.join(relative)
    };
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    let mut dirs: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        let is_dir = fs::metadata(&path).map(|meta| meta.is_dir()).unwrap_or(false);
        if is_dir {
            dirs.push(name);
        } else {
            names.push(name);
        }
    }
    dirs.retain(|name| !name.starts_with('.'));
    dirs.sort();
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
    for dir in dirs {
        let child = if relative.is_empty() {
            dir.clone()
        } else {
            format!("{relative}/{dir}")
        };
        let path = base.join(&child);
        let is_link = fs::symlink_metadata(&path)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(true);
        if !is_link {
            walk_supporting(base, id, &child, files);
        }
    }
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
