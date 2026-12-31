//! What the documentation tells people to type has to work.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serde_json::{Map, Value};

use ai_council::config;
use ai_council::models::{self, AgentDef, TaskGraph};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn pages() -> Vec<PathBuf> {
    fn collect(folder: &Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                collect(&path, found);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
                found.push(path);
            }
        }
    }

    let base = root();
    let mut found = vec![base.join("README.md")];
    collect(&base.join("docs"), &mut found);
    found
}

fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn blocks(page: &str, language: &str) -> Vec<String> {
    let opening = format!("```{language}");
    let mut result = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in page.lines() {
        match &mut current {
            None => {
                if line == opening {
                    current = Some(Vec::new());
                }
            }
            Some(lines) => {
                if line == "```" {
                    result.push(lines.join("\n"));
                    current = None;
                } else {
                    lines.push(line);
                }
            }
        }
    }
    result
}

/// Splits one shell line like Python's `shlex.split(line, comments=True)` for what the docs use.
fn split_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '#' => break,
            ch if ch.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                for next in chars.by_ref() {
                    if next == '\'' {
                        break;
                    }
                    word.push(next);
                }
            }
            '"' => {
                in_word = true;
                while let Some(next) = chars.next() {
                    match next {
                        '"' => break,
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                if escaped != '\n' {
                                    word.push(escaped);
                                }
                            }
                        }
                        _ => word.push(next),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(next) = chars.next() {
                    if next != '\n' {
                        word.push(next);
                    }
                }
            }
            _ => {
                in_word = true;
                word.push(ch);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

fn commands(page: &str) -> Vec<Vec<String>> {
    let mut result = Vec::new();
    for block in blocks(page, "sh") {
        let joined = block.replace("\\\n", " ");
        for line in joined.lines() {
            let words = split_words(line);
            if words.first().is_some_and(|word| word.ends_with("ai-council")) {
                result.push(words[1..].to_vec());
            }
        }
    }
    result
}

fn inline_commands(page: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut rest = page;
    while let Some(index) = rest.find("ai-council ") {
        let after = &rest[index + "ai-council ".len()..];
        let name: String = after
            .chars()
            .take_while(|ch| ch.is_ascii_lowercase())
            .collect();
        if !name.is_empty() {
            result.push(name);
        }
        rest = after;
    }
    result
}

fn help_for(key: &str) -> String {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(found) = cache
        .lock()
        .expect("help cache lock")
        .get(key)
        .cloned()
    {
        return found;
    }
    let binary = env!("CARGO_BIN_EXE_ai-council");
    let mut command = Command::new(binary);
    for part in key.split_whitespace() {
        command.arg(part);
    }
    let output = command
        .arg("--help")
        .output()
        .expect("run ai-council --help");
    assert!(
        output.status.success(),
        "ai-council {key} --help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8_lossy(&output.stdout).into_owned();
    cache
        .lock()
        .expect("help cache lock")
        .insert(key.to_string(), help.clone());
    help
}

fn known_commands() -> HashSet<String> {
    let help = help_for("");
    let mut known = HashSet::new();
    let mut in_commands = false;
    for line in help.lines() {
        if line == "positional arguments:" {
            in_commands = true;
            continue;
        }
        if line == "options:" {
            break;
        }
        if !in_commands {
            continue;
        }
        let Some(rest) = line.strip_prefix("    ") else {
            continue;
        };
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            continue;
        }
        if let Some(name) = rest.split_whitespace().next() {
            if name != "COMMAND" {
                known.insert(name.to_string());
            }
        }
    }
    known
}

fn option_names(help: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    for token in help.split_whitespace() {
        let cleaned = token.trim_matches(|ch: char| {
            matches!(ch, ',' | '[' | ']' | '(' | ')' | '|' | '{' | '}' | '.')
        });
        if cleaned.starts_with('-') && cleaned.len() > 1 && cleaned != "--" {
            let name = cleaned.split('=').next().unwrap_or(cleaned);
            names.insert(name.to_string());
        }
    }
    names
}

#[test]
fn test_commands_exist() {
    let known = known_commands();
    let mut failures = Vec::new();
    for page in pages() {
        let content = text(&page);
        for words in commands(&content) {
            let Some(command) = words.first() else {
                continue;
            };
            if !known.contains(command) {
                failures.push(format!(
                    "{}: unknown command {command:?} in {words:?}",
                    page.display()
                ));
                continue;
            }
            let (key, rest) = if command == "msg" {
                let action = words.get(1).cloned().unwrap_or_default();
                if action != "read" && action != "send" {
                    failures.push(format!(
                        "{}: unknown msg action {action:?} in {words:?}",
                        page.display()
                    ));
                    continue;
                }
                (format!("msg {action}"), 2)
            } else {
                (command.clone(), 1)
            };
            let allowed = option_names(&help_for(&key));
            for word in words.iter().skip(rest) {
                if word == "--" {
                    break;
                }
                if word.starts_with('-') && word.len() > 1 && word != "-" {
                    let name = word.split('=').next().unwrap_or(word);
                    if !allowed.contains(name) {
                        failures.push(format!(
                            "{}: unknown option {name:?} for {key} in {words:?}",
                            page.display()
                        ));
                    }
                }
            }
            // `--help` validates the command, option names and values through the real parser
            // and exits before any command runs.
            let output = Command::new(env!("CARGO_BIN_EXE_ai-council"))
                .args(&words)
                .arg("--help")
                .output()
                .expect("run ai-council with --help");
            if !output.status.success() {
                failures.push(format!(
                    "{}: parser rejects {:?}: {}",
                    page.display(),
                    words,
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
        }
        for name in inline_commands(&content) {
            if !known.contains(&name) {
                failures.push(format!(
                    "{}: unknown command {name:?} in text",
                    page.display()
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "documentation commands do not exist:\n{}",
        failures.join("\n")
    );
}

#[test]
fn test_links_lead_somewhere() {
    let mut failures = Vec::new();
    for page in pages() {
        let content = text(&page);
        let mut rest = content.as_str();
        while let Some(index) = rest.find("](") {
            let after = &rest[index + 2..];
            let Some(end) = after.find(')') else {
                break;
            };
            let inside = &after[..end];
            let target = inside.split('#').next().unwrap_or("").trim();
            if !target.is_empty()
                && !target.starts_with("https://")
                && !page.parent().unwrap_or(Path::new(".")).join(target).exists()
            {
                failures.push(format!("{}: missing link target {target:?}", page.display()));
            }
            rest = &after[end + 1..];
        }
    }
    assert!(
        failures.is_empty(),
        "documentation links lead nowhere:\n{}",
        failures.join("\n")
    );
}

#[test]
fn test_modules_exist() {
    let source = root().join("src");
    let rust = Regex::new(r"`(?:src/)?((?:[a-z_]+/)*[a-z_]+\.rs)`").expect("name pattern");
    let python =
        Regex::new(r"`(?:src/ai_council/)?((?:[a-z_]+/)*[a-z_]+\.py)`").expect("name pattern");
    let mut failures = Vec::new();
    for page in pages() {
        let content = text(&page);
        for captures in rust.captures_iter(&content) {
            let name = &captures[1];
            if !source.join(name).is_file() {
                failures.push(format!("{}: no module {name}", page.display()));
            }
        }
        for captures in python.captures_iter(&content) {
            let name = &captures[1];
            if !source.join("ai_council").join(name).is_file() {
                failures.push(format!("{}: no module {name}", page.display()));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "documentation names modules that do not exist:\n{}",
        failures.join("\n")
    );
}

fn toml_to_json(value: toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Integer(number) => Value::Number(number.into()),
        toml::Value::Float(number) => serde_json::Number::from_f64(number)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        toml::Value::Boolean(value) => Value::Bool(value),
        toml::Value::Datetime(value) => Value::String(value.to_string()),
        toml::Value::Array(items) => {
            Value::Array(items.into_iter().map(toml_to_json).collect())
        }
        toml::Value::Table(table) => {
            let mut object = Map::new();
            for (key, value) in table {
                object.insert(key, toml_to_json(value));
            }
            Value::Object(object)
        }
    }
}

#[test]
fn test_examples_of_files() {
    let mut failures = Vec::new();
    for page in pages() {
        let content = text(&page);
        for (index, block) in blocks(&content, "toml").into_iter().enumerate() {
            let parsed: Result<(), String> = (|| {
                let values: toml::Value =
                    toml::from_str(&block).map_err(|error| error.to_string())?;
                let mut json = toml_to_json(values);
                let object = json
                    .as_object_mut()
                    .ok_or_else(|| "example is not a table".to_string())?;
                if object.contains_key("tasks") {
                    models::parse::<TaskGraph>(json.clone()).map_err(|error| error.to_string())?;
                } else if object.contains_key("role") {
                    object.insert("id".to_string(), Value::String("mira".to_string()));
                    models::parse::<AgentDef>(json.clone()).map_err(|error| error.to_string())?;
                } else {
                    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
                    let config = temp.path().join("config");
                    fs::create_dir_all(&config).map_err(|error| error.to_string())?;
                    fs::copy(
                        root().join("config/default.toml"),
                        config.join("default.toml"),
                    )
                    .map_err(|error| error.to_string())?;
                    fs::write(config.join("local.toml"), &block)
                        .map_err(|error| error.to_string())?;
                    config::load(Some(temp.path())).map_err(|error| error.to_string())?;
                }
                Ok(())
            })();
            if let Err(error) = parsed {
                failures.push(format!(
                    "{}: TOML example {} does not fit the models: {error}",
                    page.display(),
                    index + 1
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "documentation examples do not fit the models:\n{}",
        failures.join("\n")
    );
}

#[test]
fn test_build_and_test_commands() {
    let mut failures = Vec::new();
    for page in pages() {
        let content = text(&page);
        for block in blocks(&content, "sh") {
            for line in block.replace("\\\n", " ").lines() {
                let words = split_words(line);
                let Some(first) = words.first() else {
                    continue;
                };
                match first.as_str() {
                    "cargo" => {
                        let sub = words.get(1).map(String::as_str).unwrap_or("");
                        if !matches!(sub, "build" | "test" | "install" | "run") {
                            failures.push(format!(
                                "{}: unknown cargo command {sub:?} in {line:?}",
                                page.display()
                            ));
                        }
                    }
                    "node" => {
                        if words.get(1).map(String::as_str) != Some("--test") {
                            failures.push(format!(
                                "{}: node test command without --test in {line:?}",
                                page.display()
                            ));
                        }
                        for pattern in words.iter().skip(2) {
                            if pattern.starts_with('-') {
                                continue;
                            }
                            let matches = glob::glob(&root().join(pattern).to_string_lossy())
                                .map(|paths| paths.filter_map(Result::ok).count())
                                .unwrap_or(0);
                            if matches == 0 {
                                failures.push(format!(
                                    "{}: no test files match {pattern:?}",
                                    page.display()
                                ));
                            }
                        }
                    }
                    "sh" => {
                        if let Some(script) = words.get(1) {
                            if !root().join(script).is_file() {
                                failures.push(format!(
                                    "{}: missing script {script:?}",
                                    page.display()
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "documentation build or test commands do not work:\n{}",
        failures.join("\n")
    );
}

#[test]
fn test_there_are_examples() {
    let pages = pages();
    let total: usize = pages
        .iter()
        .map(|page| commands(&text(page)).len())
        .sum();
    assert!(
        total >= 10 && pages.len() >= 4,
        "only {total} commands in {} pages",
        pages.len()
    );
}
