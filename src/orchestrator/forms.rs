//! Python module: `orchestrator/forms.py`.
//!
//! The forms in which agents answer when the office acts on the answer: reviews, plans and advice.
//!
//! The schemas are written by hand in the small subset of JSON Schema that both premium providers enforce: every property
//! is required and nothing else is allowed. What an answer means is still checked here, because juniors only see the form
//! in their prompt, and because no answer of a model may give a task more authority than the person gave it.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::LazyLock;

use serde::de::{self, DeserializeOwned};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::compat;
use crate::models::{
    ChangeType, Invalid, Level, Role, TaskContract, TaskGraph, TaskKind, TaskSpec, TurnResult,
    parse,
};
use crate::security::protected::{TEST_TOOLING, is_narrower, matches};

pub const MAX_TASKS: usize = 100; // of one plan; the planner is told

pub static WORKERS: LazyLock<HashMap<TaskKind, Role>> = LazyLock::new(|| {
    HashMap::from([
        (TaskKind::Implement, Role::JuniorDeveloper),
        (TaskKind::Test, Role::JuniorTester),
        (TaskKind::Document, Role::Documentation),
        (TaskKind::Research, Role::JuniorExplorer),
    ])
});

fn object(properties: Vec<(&str, Value)>) -> Value {
    let required: Vec<Value> = properties
        .iter()
        .map(|(key, _)| Value::String((*key).to_string()))
        .collect();
    let mut map = Map::new();
    for (key, value) in properties {
        map.insert(key.to_string(), value);
    }
    let mut root = Map::new();
    root.insert("type".to_string(), Value::String("object".to_string()));
    root.insert("properties".to_string(), Value::Object(map));
    root.insert("required".to_string(), Value::Array(required));
    root.insert("additionalProperties".to_string(), Value::Bool(false));
    Value::Object(root)
}

fn list(of: Value) -> Value {
    let mut root = Map::new();
    root.insert("type".to_string(), Value::String("array".to_string()));
    root.insert("items".to_string(), of);
    Value::Object(root)
}

fn choice(values: &[&str]) -> Value {
    let mut root = Map::new();
    root.insert("type".to_string(), Value::String("string".to_string()));
    root.insert(
        "enum".to_string(),
        Value::Array(
            values
                .iter()
                .map(|value| Value::String((*value).to_string()))
                .collect(),
        ),
    );
    Value::Object(root)
}

fn text() -> Value {
    json!({"type": "string"})
}

fn nullable(kind: &str) -> Value {
    json!({"type": [kind, "null"]})
}

pub static SCHEMAS: LazyLock<HashMap<TaskKind, Value>> = LazyLock::new(|| {
    let verdict = object(vec![
        ("verdict", choice(&["approve", "changes"])),
        (
            "findings",
            list(object(vec![
                ("file", text()),
                ("line", nullable("integer")),
                ("problem", text()),
            ])),
        ),
    ]);
    let advice = object(vec![
        ("advice", text()),
        ("needs_person", json!({"type": "boolean"})),
    ]);
    let rescue = object(vec![
        ("explanation", text()),
        (
            "files",
            list(object(vec![
                ("path", text()),
                ("content", nullable("string")),
            ])),
        ),
        (
            "edits",
            list(object(vec![
                ("path", text()),
                ("old", text()),
                ("new", text()),
            ])),
        ),
        ("checks", list(text())),
    ]);
    let plan = object(vec![
        ("summary", text()),
        (
            "decisions",
            list(object(vec![("title", text()), ("reason", text())])),
        ),
        (
            "tasks",
            list(object(vec![
                ("key", text()),
                ("objective", text()),
                ("specification", text()),
                (
                    "kind",
                    choice(&["implement", "test", "document", "research"]),
                ),
                (
                    "change",
                    choice(
                        &ChangeType::ALL
                            .iter()
                            .map(|kind| kind.as_str())
                            .collect::<Vec<_>>(),
                    ),
                ),
                ("permitted_paths", list(text())),
                ("checks", list(text())),
                ("acceptance_criteria", list(text())),
                (
                    "risk",
                    choice(
                        &Level::ALL
                            .iter()
                            .map(|level| level.as_str())
                            .collect::<Vec<_>>(),
                    ),
                ),
                ("depends_on", list(text())),
            ])),
        ),
    ]);
    let judgement = object(vec![
        (
            "decision",
            choice(&["merge", "merge_after_fixes", "show_fixes", "person"]),
        ),
        ("reason", text()),
        (
            "comments",
            list(object(vec![
                ("id", json!({"type": "integer"})),
                ("valid", json!({"type": "boolean"})),
                ("reason", text()),
            ])),
        ),
        (
            "fixes",
            list(object(vec![
                ("title", text()),
                ("instructions", text()),
            ])),
        ),
    ]);
    HashMap::from([
        (TaskKind::Review, verdict),
        (TaskKind::Plan, plan),
        (TaskKind::Advice, advice),
        (TaskKind::Rescue, rescue),
        (TaskKind::Judge, judgement),
    ])
});

/// The text tells the agent what to correct.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct FormError(pub String);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub summary: String,
    pub decisions: Vec<(String, String)>,
    pub graph: TaskGraph,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advice {
    pub advice: String,
    #[serde(default)]
    pub needs_person: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NewFile {
    pub path: String,
    pub content: Option<String>, // None: the file is deleted
}

impl<'de> Deserialize<'de> for NewFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            path: String,
            content: Value,
        }
        let fields = Fields::deserialize(deserializer)?;
        let content = match fields.content {
            Value::Null => None,
            Value::String(value) => Some(value),
            _ => return Err(de::Error::custom("Input should be a valid string")),
        };
        Ok(NewFile {
            path: fields.path,
            content,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub path: String,
    pub old: String, // text that is in the file exactly once
    pub new: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rescue {
    /// A change that a senior agent wrote itself.
    pub explanation: String,
    #[serde(default)]
    pub files: Vec<NewFile>,
    #[serde(default)]
    pub edits: Vec<Edit>,
    /// all commands that judge the task from now on; empty: as before
    #[serde(default)]
    pub checks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opinion {
    pub id: i64,
    pub valid: bool,
    pub reason: String,
}

fn deserialize_fix_title<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let title = String::deserialize(deserializer)?;
    if title.is_empty() {
        return Err(de::Error::custom("String should have at least 1 character"));
    }
    Ok(title)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fix {
    #[serde(deserialize_with = "deserialize_fix_title")]
    pub title: String,
    pub instructions: String,
}

fn deserialize_decision<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let decision = String::deserialize(deserializer)?;
    match decision.as_str() {
        "merge" | "merge_after_fixes" | "show_fixes" | "person" => Ok(decision),
        _ => Err(de::Error::custom(
            "Input should be 'merge', 'merge_after_fixes', 'show_fixes' or 'person'",
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Judgement {
    /// What a senior agent decided about a pull request.
    #[serde(deserialize_with = "deserialize_decision")]
    pub decision: String,
    pub reason: String,
    #[serde(default)]
    pub comments: Vec<Opinion>,
    #[serde(default)]
    pub fixes: Vec<Fix>,
}

/// The filled-in form: the structured answer, or the last JSON object in the text.
pub fn answer(result: &TurnResult) -> Option<Value> {
    if let Some(Value::Object(map)) = &result.structured {
        return Some(Value::Object(map.clone()));
    }
    let text = result
        .text
        .trim_end_matches(|ch| matches!(ch, ' ' | '\n' | '`'));
    for (start, ch) in text.char_indices() {
        if ch != '{' {
            continue;
        }
        let slice = &text[start..];
        let mut stream = serde_json::Deserializer::from_str(slice).into_iter::<Value>();
        if let Some(Ok(value)) = stream.next() {
            if stream.byte_offset() == slice.len() {
                return Some(value);
            }
        }
    }
    None
}

fn explain(error: Invalid) -> String {
    format!("{}: {}", error.path, error.reason)
}

fn parse_form<T: DeserializeOwned>(result: &TurnResult) -> Result<T, FormError> {
    let value = answer(result).unwrap_or(Value::Null);
    parse::<T>(value).map_err(|error| FormError(explain(error)))
}

pub fn read_advice(result: &TurnResult) -> Result<Advice, FormError> {
    let found: Advice = parse_form(result)?;
    if found.advice.trim().is_empty() {
        return Err(FormError("the advice is empty".to_string()));
    }
    Ok(found)
}

/// The change of a senior agent, limited to what `contract`, the one of the task that is stuck, allows. `fixed`: the
/// commands of the person among the checks of the task, which have to stay.
pub fn read_rescue<F: AsRef<str>>(
    result: &TurnResult,
    contract: &TaskContract,
    fixed: &[F],
) -> Result<Rescue, FormError> {
    let mut found: Rescue = parse_form(result)?;
    if found.explanation.trim().is_empty() {
        return Err(FormError("the explanation is empty".to_string()));
    }
    if found.files.is_empty() && found.edits.is_empty() && found.checks.is_empty() {
        return Err(FormError(
            "the answer changes nothing: there are no files, edits or checks".to_string(),
        ));
    }
    let mut files: HashSet<String> = HashSet::new();
    for file in &found.files {
        check_path(&file.path, contract)?;
        if !files.insert(file.path.clone()) {
            return Err(FormError(format!(
                "the path {} is in files twice",
                file.path
            )));
        }
    }
    for edit in &found.edits {
        check_path(&edit.path, contract)?;
        if files.contains(&edit.path) {
            return Err(FormError(format!(
                "the path {} is in files and in edits; use only one of the two lists",
                edit.path
            )));
        }
        if edit.old.is_empty() {
            return Err(FormError(format!(
                "the edit of {} has an empty old text",
                edit.path
            )));
        }
        if edit.old == edit.new {
            return Err(FormError(format!(
                "the edit of {} changes nothing: old and new are the same",
                edit.path
            )));
        }
    }
    let mut checks: Vec<String> = Vec::new();
    for check in &found.checks {
        if !checks.contains(check) {
            checks.push(check.clone());
        }
    }
    if !checks.is_empty() {
        for check in &checks {
            if check.trim().is_empty() {
                return Err(FormError("a check is empty".to_string()));
            }
        }
        let missing: Vec<&str> = fixed
            .iter()
            .map(|command| command.as_ref())
            .filter(|command| !checks.iter().any(|check| check.as_str() == *command))
            .collect();
        if !missing.is_empty() {
            return Err(FormError(format!(
                "the checks must include the person's commands word for word: {}",
                missing.join(", ")
            )));
        }
    }
    found.checks = checks;
    Ok(found)
}

fn check_path(path: &str, contract: &TaskContract) -> Result<(), FormError> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.to_lowercase() == ".git"
        });
    if bad {
        return Err(FormError(format!(
            "the path {} is not allowed: use a relative path without empty, '.', '..' or '.git' parts",
            compat::repr_str(path)
        )));
    }
    if let Some(hit) = matches(
        path,
        contract.acceptance_paths.iter().map(String::as_str),
    ) {
        return Err(FormError(format!(
            "the path {path} is an acceptance test ({hit}) and may not be changed by this task"
        )));
    }
    if matches(
        path,
        contract.permitted_paths.iter().map(String::as_str),
    )
    .is_none()
    {
        return Err(FormError(format!(
            "the path {path} is outside what this task may change: {}",
            contract.permitted_paths.join(", ")
        )));
    }
    Ok(())
}

/// `comments`: the ids that need exactly one opinion each, unless it is None.
pub fn read_judgement(
    result: &TurnResult,
    comments: Option<&[i64]>,
) -> Result<Judgement, FormError> {
    let mut found: Judgement = parse_form(result)?;
    if found.decision == "merge" && !found.fixes.is_empty() {
        found.decision = "merge_after_fixes".to_string(); // what has to be corrected is corrected before
    }
    if (found.decision == "merge_after_fixes" || found.decision == "show_fixes")
        && found.fixes.is_empty()
    {
        return Err(FormError(format!(
            "the decision is {}, but no fix is described",
            found.decision
        )));
    }
    if let Some(comments) = comments {
        let mut got: Vec<i64> = found.comments.iter().map(|opinion| opinion.id).collect();
        got.sort();
        let mut wanted: Vec<i64> = comments.to_vec();
        wanted.sort();
        if got != wanted {
            let rendered = if comments.is_empty() {
                "none".to_string()
            } else {
                comments
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            return Err(FormError(format!(
                "`comments` needs exactly one entry for each comment of Copilot; their numbers are: {rendered}"
            )));
        }
    }
    Ok(found)
}

fn general(kind: &str, message: impl std::fmt::Display) -> FormError {
    FormError(format!(
        "the plan does not have the required form: {kind} {message}"
    ))
}

fn general_key(key: &str) -> FormError {
    general("KeyError", compat::repr_str(key))
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => compat::repr_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(python_repr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(key, item)| format!("{}: {}", compat::repr_str(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().map(|number| number != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    }
}

fn python_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn python_iterable(value: &Value) -> Result<Vec<Value>, FormError> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::String(text) => Ok(text
            .chars()
            .map(|ch| Value::String(ch.to_string()))
            .collect()),
        Value::Object(entries) => Ok(entries
            .keys()
            .map(|key| Value::String(key.clone()))
            .collect()),
        other => Err(general(
            "TypeError",
            format!("'{}' object is not iterable", python_type(other)),
        )),
    }
}

fn take_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// The tasks of a plan, limited to what the contract of the planning task allows. The person's own checks judge the
/// whole result in a last task, because a single step can seldom satisfy them alone.
pub fn read_plan(result: &TurnResult, contract: &TaskContract) -> Result<Plan, FormError> {
    let Some(form) = answer(result) else {
        return Err(FormError(
            "there is no plan in the required form".to_string(),
        ));
    };
    let Value::Object(fields) = &form else {
        return Err(general("TypeError", "the plan must be an object"));
    };
    let tasks = fields
        .get("tasks")
        .ok_or_else(|| general_key("tasks"))?;
    let items = python_iterable(tasks)?;
    if items.is_empty() || items.len() > MAX_TASKS {
        return Err(FormError(format!(
            "a plan needs between 1 and {MAX_TASKS} tasks, this one has {}",
            items.len()
        )));
    }
    let mut specs = Vec::with_capacity(items.len() + 1);
    for item in &items {
        specs.push(spec(item, contract)?);
    }
    if !contract.validation.is_empty()
        || !contract.acceptance_paths.is_empty()
        || !contract.required_artifacts.is_empty()
    {
        let whole = final_spec(&specs, contract);
        specs.push(whole);
    }
    let decisions = match fields.get("decisions") {
        Some(value) if python_truthy(value) => {
            let entries = python_iterable(value)?;
            let mut decisions = Vec::with_capacity(entries.len());
            for entry in &entries {
                let Value::Object(entry) = entry else {
                    return Err(general(
                        "TypeError",
                        format!(
                            "'{}' object is not subscriptable",
                            python_type(entry)
                        ),
                    ));
                };
                let title = entry.get("title").ok_or_else(|| general_key("title"))?;
                let reason = entry.get("reason").ok_or_else(|| general_key("reason"))?;
                decisions.push((
                    take_chars(&python_str(title), 200),
                    take_chars(&python_str(reason), 4000),
                ));
            }
            decisions
        }
        _ => Vec::new(),
    };
    let summary = match fields.get("summary") {
        Some(value) => python_str(value),
        None => String::new(),
    };
    let graph_value = serde_json::to_value(TaskGraph { tasks: specs })
        .map_err(|error| general("ValueError", error))?;
    let graph = parse::<TaskGraph>(graph_value).map_err(|error| FormError(explain(error)))?;
    Ok(Plan {
        summary,
        decisions,
        graph,
    })
}

fn spec(item: &Value, parent: &TaskContract) -> Result<TaskSpec, FormError> {
    let Value::Object(item) = item else {
        return Err(general(
            "TypeError",
            format!(
                "'{}' object is not subscriptable",
                python_type(item)
            ),
        ));
    };
    let key_value = item.get("key").ok_or_else(|| general_key("key"))?;
    let key = python_str(key_value);
    let kind_value = item.get("kind").ok_or_else(|| general_key("kind"))?;
    let kind = match kind_value {
        Value::String(name) => match TaskKind::from_str(name) {
            Ok(kind) if WORKERS.contains_key(&kind) => Some(kind),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| {
        FormError(format!(
            "task {key}: unknown kind {}",
            python_repr(kind_value)
        ))
    })?;
    let paths = match item.get("permitted_paths") {
        Some(value) if python_truthy(value) => match value {
            Value::Array(items) => {
                let mut paths = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::String(path) => paths.push(path.clone()),
                        _ => {
                            return Err(general(
                                "AttributeError",
                                format!(
                                    "'{}' object has no attribute 'casefold'",
                                    python_type(item)
                                ),
                            ));
                        }
                    }
                }
                paths
            }
            _ => {
                return Err(general(
                    "TypeError",
                    format!("'{}' object is not iterable", python_type(value)),
                ));
            }
        },
        _ => parent.permitted_paths.clone(),
    };
    let tooling: Vec<String> = paths
        .iter()
        .filter(|path| {
            !parent.permitted_paths.contains(path)
                && matches(path.as_str(), TEST_TOOLING.iter().copied()).is_some()
        })
        .cloned()
        .collect();
    if !tooling.is_empty() {
        return Err(FormError(format!(
            "task {key}: only the person can permit test or build configuration, by exact name: [{}]",
            tooling
                .iter()
                .map(|path| compat::repr_str(path))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let wide: Vec<String> = paths
        .iter()
        .filter(|path| !is_narrower(path, &parent.permitted_paths))
        .cloned()
        .collect();
    if !wide.is_empty() {
        return Err(FormError(format!(
            "task {key}: outside of what may be changed ({}): [{}]",
            parent.permitted_paths.join(", "),
            wide.iter()
                .map(|path| compat::repr_str(path))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let objective = item
        .get("objective")
        .ok_or_else(|| general_key("objective"))?;
    let specification = match item.get("specification") {
        Some(value) if python_truthy(value) => value.clone(),
        _ => Value::String(String::new()),
    };
    let checks = match item.get("checks") {
        Some(value) if python_truthy(value) => {
            let entries = python_iterable(value)?;
            Value::Array(
                entries
                    .into_iter()
                    .map(|run| json!({"run": run}))
                    .collect(),
            )
        }
        _ => Value::Array(Vec::new()),
    };
    let acceptance_criteria = match item.get("acceptance_criteria") {
        Some(value) if python_truthy(value) => value.clone(),
        _ => Value::Array(Vec::new()),
    };
    let child_risk = match item.get("risk") {
        None => Level::Medium,
        Some(Value::String(value)) => {
            Level::from_str(value).map_err(|error| general("ValueError", error))?
        }
        Some(other) => {
            return Err(general(
                "ValueError",
                format!("{} is not a valid Level", python_str(other)),
            ));
        }
    };
    let risk = if rank(child_risk) >= rank(parent.risk) {
        child_risk
    } else {
        parent.risk
    };
    let role = *WORKERS.get(&kind).expect("worker role");
    let mut contract_fields = Map::new();
    contract_fields.insert("objective".to_string(), objective.clone());
    contract_fields.insert("specification".to_string(), specification);
    contract_fields.insert("kind".to_string(), Value::String(kind.as_str().to_string()));
    contract_fields.insert("change".to_string(), item.get("change").cloned().unwrap_or(Value::Null));
    contract_fields.insert("role".to_string(), Value::String(role.as_str().to_string()));
    contract_fields.insert(
        "permitted_paths".to_string(),
        Value::Array(paths.into_iter().map(Value::String).collect()),
    );
    contract_fields.insert(
        "acceptance_paths".to_string(),
        serde_json::to_value(&parent.acceptance_paths)
            .map_err(|error| general("ValueError", error))?,
    );
    contract_fields.insert("validation".to_string(), checks);
    contract_fields.insert("acceptance_criteria".to_string(), acceptance_criteria);
    contract_fields.insert("risk".to_string(), Value::String(risk.as_str().to_string()));
    contract_fields.insert(
        "data_policy".to_string(),
        Value::String(parent.data_policy.as_str().to_string()),
    );
    contract_fields.insert(
        "deadline".to_string(),
        serde_json::to_value(parent.deadline).map_err(|error| general("ValueError", error))?,
    );
    contract_fields.insert(
        "budget".to_string(),
        serde_json::to_value(&parent.budget).map_err(|error| general("ValueError", error))?,
    );
    let contract = parse::<TaskContract>(Value::Object(contract_fields))
        .map_err(|error| FormError(explain(error)))?;
    let depends_on = match item.get("depends_on") {
        Some(value) if python_truthy(value) => value.clone(),
        _ => Value::Array(Vec::new()),
    };
    let spec_value = json!({
        "key": key,
        "depends_on": depends_on,
        "contract": serde_json::to_value(&contract)
            .map_err(|error| general("ValueError", error))?,
    });
    parse::<TaskSpec>(spec_value).map_err(|error| FormError(explain(error)))
}

fn final_spec(specs: &[TaskSpec], parent: &TaskContract) -> TaskSpec {
    let needed: HashSet<&str> = specs
        .iter()
        .flat_map(|spec| spec.depends_on.iter().map(String::as_str))
        .collect();
    let contract = TaskContract {
        objective: "Make sure that all parts work together".to_string(),
        specification: format!(
            "The parts of this objective are finished and merged. Run the checks below. If they pass, change nothing. Otherwise repair the cause, not the check.\n\nThe objective was:\n{}",
            parent.objective
        ),
        kind: TaskKind::Test,
        change: Some(ChangeType::Fix),
        role: Role::JuniorDebugger,
        agent: None,
        permitted_paths: parent.permitted_paths.clone(),
        acceptance_paths: parent.acceptance_paths.clone(),
        validation: parent.validation.clone(),
        acceptance_criteria: parent.acceptance_criteria.clone(),
        required_artifacts: parent.required_artifacts.clone(),
        complexity: Level::Low,
        risk: parent.risk,
        data_policy: parent.data_policy,
        deadline: parent.deadline,
        budget: parent.budget.clone(),
    };
    TaskSpec {
        key: "whole".to_string(),
        depends_on: specs
            .iter()
            .filter(|spec| !needed.contains(spec.key.as_str()))
            .map(|spec| spec.key.clone())
            .collect(),
        priority: 0,
        contract,
    }
}

fn rank(level: Level) -> usize {
    match level {
        Level::Low => 0,
        Level::Medium => 1,
        Level::High => 2,
    }
}
