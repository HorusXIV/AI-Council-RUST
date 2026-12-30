//! Python module: `outline.py`.
//!
//! The talk at the start of a job. A model of FHNW asks what the agents cannot find out themselves and writes the job
//! down; the person confirms it. After that nobody has to be asked any more, so what is open is asked here.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::marker::PhantomData;
use std::path::Path;
use std::sync::LazyLock;

use async_trait::async_trait;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::models::{RepoGlob, relative_glob};
use crate::security::protected::{LOCKS, redact};
use crate::security::reading::{MAX_AT_ONCE, Reader};

pub const ROUNDS: usize = 2; // of questions, at most; a third one only asked for trifles
pub const AT_ONCE: usize = 5; // questions in one round, at most
pub const ATTEMPTS: usize = 2; // for one answer of the model
pub const MAX_PROJECT: usize = 60_000; // characters of the project that the model sees
pub const MAX_REFERENCE: usize = 200_000; // of all folders next to it, which the job is often about
pub const TELLING: &[&str] = &[
    // files that say what a project is and how it is checked
    "README.md",
    "README.rst",
    "README.txt",
    "README",
    "CLAUDE.md",
    "AGENTS.md",
    "PLAN.md",
    "CONTRIBUTING.md",
    "pyproject.toml",
    "setup.cfg",
    "tox.ini",
    "noxfile.py",
    "package.json",
    "Cargo.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "CMakeLists.txt",
    "Makefile",
    "justfile",
    "composer.json",
    "Gemfile",
];

/// The model gave no usable answer. The text says why, for the person.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct OutlineError(pub String);

/// A failure of the talk: either the model gave no usable answer, or the callback itself failed.
#[derive(Debug, PartialEq, Eq)]
pub enum FormError<E> {
    Outline(OutlineError),
    Ask(E),
}

impl<E> From<OutlineError> for FormError<E> {
    fn from(error: OutlineError) -> Self {
        FormError::Outline(error)
    }
}

impl<E: fmt::Display> fmt::Display for FormError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormError::Outline(error) => error.fmt(formatter),
            FormError::Ask(error) => error.fmt(formatter),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for FormError<E> {}

/// A prompt and the JSON schema of the answer; its error passes through unchanged.
#[async_trait(?Send)]
pub trait Ask {
    type Error;

    async fn ask(&mut self, prompt: &str, schema: &Value) -> Result<String, Self::Error>;
}

/// Somebody to talk to, such as in the terminal.
pub trait Person {
    fn say(&mut self, text: &str);

    /// The answer without white space around it; `suggestion` if the person says nothing.
    fn ask(&mut self, question: &str, suggestion: &str) -> String;

    fn show(&mut self, outline: &Outline);
}

fn string_value<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    struct StringVisitor;

    impl<'de> Visitor<'de> for StringVisitor {
        type Value = String;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a valid string")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Ok(value.to_string())
        }

        fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
            Ok(value)
        }

        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Err(E::custom("Input should be a valid string"))
        }

        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Err(E::custom("Input should be a valid string"))
        }

        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Err(E::custom("Input should be a valid string"))
        }

        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Err(E::custom("Input should be a valid string"))
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Err(E::custom("Input should be a valid string"))
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Err(E::custom("Input should be a valid string"))
        }

        fn visit_some<D: Deserializer<'de>>(self, _: D) -> Result<Self::Value, D::Error> {
            Err(de::Error::custom("Input should be a valid string"))
        }

        fn visit_map<A: MapAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
            Err(de::Error::custom("Input should be a valid string"))
        }

        fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
            Err(de::Error::custom("Input should be a valid string"))
        }
    }

    deserializer.deserialize_any(StringVisitor)
}

struct PyString(String);

impl<'de> Deserialize<'de> for PyString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        string_value(deserializer).map(PyString)
    }
}

fn deserialize_text<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    string_value(deserializer)
}

fn deserialize_nonempty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = string_value(deserializer)?;
    if value.is_empty() {
        return Err(de::Error::custom("String should have at least 1 character"));
    }
    Ok(value)
}

fn deserialize_objective<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = deserialize_nonempty(deserializer)?;
    let length = value.chars().count();
    if length > 4000 {
        return Err(de::Error::custom(
            "String should have at most 4000 characters",
        ));
    }
    Ok(value)
}

fn deserialize_specification<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = string_value(deserializer)?;
    let length = value.chars().count();
    if length > 60_000 {
        return Err(de::Error::custom(
            "String should have at most 60000 characters",
        ));
    }
    Ok(value)
}

fn invalid_list<T, E: de::Error>() -> Result<T, E> {
    Err(E::custom("Input should be a valid list"))
}

struct PyList<T>(Vec<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for PyList<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ListVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ListVisitor<T> {
            type Value = Vec<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a valid list")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<T>()? {
                    items.push(item);
                }
                Ok(items)
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                invalid_list()
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                invalid_list()
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                invalid_list()
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                invalid_list()
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                invalid_list()
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                invalid_list()
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                invalid_list()
            }

            fn visit_some<D: Deserializer<'de>>(self, _: D) -> Result<Self::Value, D::Error> {
                invalid_list()
            }

            fn visit_map<A: MapAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
                invalid_list()
            }
        }

        deserializer
            .deserialize_any(ListVisitor(PhantomData))
            .map(PyList)
    }
}

fn deserialize_questions<'de, D>(deserializer: D) -> Result<Vec<Question>, D::Error>
where
    D: Deserializer<'de>,
{
    PyList::<Question>::deserialize(deserializer).map(|list| list.0)
}

fn deserialize_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    PyList::<PyString>::deserialize(deserializer).map(|list| {
        list.0
            .into_iter()
            .map(|item| item.0)
            .collect::<Vec<String>>()
    })
}

fn deserialize_answers<'de, D>(deserializer: D) -> Result<Vec<(String, String)>, D::Error>
where
    D: Deserializer<'de>,
{
    PyList::<(String, String)>::deserialize(deserializer).map(|list| list.0)
}

struct ValidGlob(String);

impl<'de> Deserialize<'de> for ValidGlob {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = string_value(deserializer)?;
        relative_glob(&value)
            .map_err(|error| de::Error::custom(format!("Value error, {error}")))?;
        Ok(ValidGlob(value))
    }
}

fn deserialize_globs<'de, D>(deserializer: D) -> Result<Vec<RepoGlob>, D::Error>
where
    D: Deserializer<'de>,
{
    let list = PyList::<ValidGlob>::deserialize(deserializer)?;
    Ok(list.0.into_iter().map(|glob| glob.0).collect())
}

fn default_permitted_paths() -> Vec<RepoGlob> {
    vec!["**".to_string()]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    #[serde(deserialize_with = "deserialize_nonempty")]
    pub question: String,
    #[serde(default, deserialize_with = "deserialize_text")]
    pub suggestion: String,
}

/// What the person confirms and the office then works on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outline {
    #[serde(deserialize_with = "deserialize_objective")]
    pub objective: String,
    #[serde(default, deserialize_with = "deserialize_specification")]
    pub specification: String,
    #[serde(
        default = "default_permitted_paths",
        deserialize_with = "deserialize_globs"
    )]
    pub permitted_paths: Vec<RepoGlob>,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    pub checks: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    pub acceptance_criteria: Vec<String>,
}

/// Everything that the person said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Talk {
    pub wish: String,
    /// question and answer
    #[serde(default, deserialize_with = "deserialize_answers")]
    pub answers: Vec<(String, String)>,
    /// what the person said about earlier outlines
    #[serde(default, deserialize_with = "deserialize_string_list")]
    pub remarks: Vec<String>,
}

impl Default for Talk {
    fn default() -> Self {
        Talk {
            wish: String::new(),
            answers: Vec::new(),
            remarks: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Questions {
    #[serde(deserialize_with = "deserialize_questions")]
    questions: Vec<Question>,
}

fn texts() -> Value {
    json!({"type": "array", "items": {"type": "string"}})
}

fn object(properties: Vec<(&str, Value)>) -> Value {
    let required: Vec<Value> = properties
        .iter()
        .map(|(name, _)| Value::String((*name).to_string()))
        .collect();
    let mut fields = Map::new();
    for (name, value) in properties {
        fields.insert(name.to_string(), value);
    }
    let mut result = Map::new();
    result.insert("type".to_string(), Value::String("object".to_string()));
    result.insert("properties".to_string(), Value::Object(fields));
    result.insert("required".to_string(), Value::Array(required));
    result.insert("additionalProperties".to_string(), Value::Bool(false));
    Value::Object(result)
}

pub static QUESTIONS: LazyLock<Value> = LazyLock::new(|| {
    object(vec![(
        "questions",
        json!({
            "type": "array",
            "items": object(vec![
                ("question", json!({"type": "string"})),
                ("suggestion", json!({"type": "string"})),
            ]),
        }),
    )])
});

pub static OUTLINE: LazyLock<Value> = LazyLock::new(|| {
    object(vec![
        ("objective", json!({"type": "string"})),
        ("specification", json!({"type": "string"})),
        ("permitted_paths", texts()),
        ("checks", texts()),
        ("acceptance_criteria", texts()),
    ])
});

pub const ASKING: &str = r#"You prepare a job for a team of AI agents that then works alone for hours and can ask nobody. Below are the project and
what the person wants. Ask what the team has to know and can neither find in the project nor sensibly decide itself: the
goal and its limits, what must not change, what happens in the important special cases, how the person will see that it
is right.
- At most 5 questions, the most important first, each short and about one thing, in the language of the person.
- `suggestion`: the answer that you would choose. The person can accept it with one key.
- The team chooses and adds dependencies on its own, if they can be downloaded. Never ask about that.
- Do not ask what the project or an earlier answer already says, nor about taste in the code, nor anything that would
  not change the result. The team reads all files; do not ask what is in one that you do not see, and assume nothing.
- If nothing important is open, return no questions. That is better than a question that does not matter."#;

pub const WRITING: &str = r#"You write down a job for a team of AI agents that then works alone for hours and can ask nobody. Below are the project
and what the person said. The person reads and confirms your text, so write in the language of the person.
- `objective`: what to do, in one sentence of at most 15 words that starts with a verb, such as "Add a --quiet flag to
  the report command". The branch is named after it.
- `specification`: everything that was said and decided, as clear statements, with the names of files and functions that
  matter. At the end, under "Assumptions:", what you decided yourself because nobody said it. Invent no requirements.
  Say nothing about how code works that you do not see here. Name the file instead; the team reads it.
- `permitted_paths`: globs of what may be changed, relative to the project, such as "src/**". ["**"] if it is not clear.
  The tests and the documentation that belong to the work are part of it, so there has to be a place for them.
  Files that configure tests or builds, such as "pyproject.toml" or "package.json", are protected: name those that the
  job has to create or change one by one, also next to "**". That includes the one in which the project lists its
  dependencies, because the team may add some.
- `checks`: shell commands that judge the whole result and that this project already has: its tests, linter or build.
  They run in a clean copy, where only package managers have network. Take them from the project's own files; an empty
  list if there are none.
  For a new project, say in the specification with which of the programs that are there it is written and tested.
- `acceptance_criteria`: what a reviewer can see in the result, one short sentence each."#;

/// What the model is told about the project in the folder `root`: the list of its files, then their contents if all
/// of them together, without lock files, have at most `limit` bytes. Otherwise only the contents of those in TELLING
/// that are there, from the root folder. TELLING comes first, in its order. If contents are missing, a sentence at the
/// end says so. Uses `Reader`, which leaves out secrets and follows no links. `prefix` is prepended to the names.
pub fn overview(
    root: &Path,
    prefix: Option<&str>,
    title: Option<&str>,
    limit: Option<usize>,
) -> io::Result<String> {
    let limit = limit.unwrap_or(MAX_PROJECT);
    let prefix = prefix.unwrap_or("");
    let title = title.unwrap_or("Files of the project:");
    let mut reader = Reader::new(root, limit, prefix);
    let names = reader.names();
    let mut shown: Vec<String> = TELLING
        .iter()
        .filter(|name| names.iter().any(|listed| listed == *name))
        .map(|name| (*name).to_string())
        .collect();
    let others: Vec<String> = names
        .iter()
        .filter(|name| !shown.contains(name) && !LOCKS.contains_key(basename(name)))
        .cloned()
        .collect();
    let mut total: u64 = 0;
    for name in shown.iter().chain(others.iter()) {
        total = total.saturating_add(fs::symlink_metadata(root.join(name))?.len());
    }
    if total <= limit as u64 {
        shown.extend(others);
    }
    let mut quoted: Vec<String> = Vec::new();
    let mut index = 0;
    while index < shown.len() {
        let end = (index + MAX_AT_ONCE).min(shown.len());
        quoted.push(reader.quote(&shown[index..end]));
        index += MAX_AT_ONCE;
    }
    let rest = if shown.len() < names.len() {
        "What the other files of this list contain is not shown here."
    } else {
        ""
    };
    let listing = reader.listing(title);
    let mut parts: Vec<String> = Vec::new();
    if !listing.is_empty() {
        parts.push(listing);
    }
    for part in quoted {
        if !part.is_empty() {
            parts.push(part);
        }
    }
    if !rest.is_empty() {
        parts.push(rest.to_string());
    }
    Ok(parts.join("\n\n"))
}

fn basename(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

fn check_string(
    value: &Value,
    path: &str,
    min: Option<usize>,
    max: Option<usize>,
    problems: &mut Vec<(String, String)>,
) -> Option<String> {
    let Value::String(value) = value else {
        problems.push((
            path.to_string(),
            "Input should be a valid string".to_string(),
        ));
        return None;
    };
    let length = value.chars().count();
    if let Some(min) = min {
        if length < min {
            let unit = if min == 1 { "character" } else { "characters" };
            problems.push((
                path.to_string(),
                format!("String should have at least {min} {unit}"),
            ));
            return None;
        }
    }
    if let Some(max) = max {
        if length > max {
            problems.push((
                path.to_string(),
                format!("String should have at most {max} characters"),
            ));
            return None;
        }
    }
    Some(value.clone())
}

fn check_string_list(
    value: &Value,
    path: &str,
    problems: &mut Vec<(String, String)>,
) -> Option<Vec<String>> {
    let Value::Array(items) = value else {
        problems.push((path.to_string(), "Input should be a valid list".to_string()));
        return None;
    };
    let mut result = Vec::new();
    let mut valid = true;
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}.{index}");
        match check_string(item, &item_path, None, None, problems) {
            Some(text) => result.push(text),
            None => valid = false,
        }
    }
    valid.then_some(result)
}

fn check_globs(
    value: &Value,
    path: &str,
    problems: &mut Vec<(String, String)>,
) -> Option<Vec<RepoGlob>> {
    let Value::Array(items) = value else {
        problems.push((path.to_string(), "Input should be a valid list".to_string()));
        return None;
    };
    let mut result = Vec::new();
    let mut valid = true;
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}.{index}");
        let Some(text) = check_string(item, &item_path, None, None, problems) else {
            valid = false;
            continue;
        };
        match relative_glob(&text) {
            Ok(glob) => result.push(glob),
            Err(error) => {
                problems.push((item_path, format!("Value error, {error}")));
                valid = false;
            }
        }
    }
    valid.then_some(result)
}

fn check_question(
    value: &Value,
    path: &str,
    problems: &mut Vec<(String, String)>,
) -> Option<Question> {
    let Value::Object(fields) = value else {
        problems.push((
            path.to_string(),
            "Input should be a valid dictionary or instance of Question".to_string(),
        ));
        return None;
    };
    let question = match fields.get("question") {
        None => {
            problems.push((format!("{path}.question"), "Field required".to_string()));
            None
        }
        Some(value) => check_string(value, &format!("{path}.question"), Some(1), None, problems),
    };
    let suggestion = match fields.get("suggestion") {
        None => Some(String::new()),
        Some(value) => check_string(value, &format!("{path}.suggestion"), None, None, problems),
    };
    for key in fields.keys() {
        if key != "question" && key != "suggestion" {
            problems.push((
                format!("{path}.{key}"),
                "Extra inputs are not permitted".to_string(),
            ));
        }
    }
    Some(Question {
        question: question?,
        suggestion: suggestion?,
    })
}

fn check_questions(
    value: &Value,
    path: &str,
    problems: &mut Vec<(String, String)>,
) -> Option<Vec<Question>> {
    let Value::Array(items) = value else {
        problems.push((path.to_string(), "Input should be a valid list".to_string()));
        return None;
    };
    let mut result = Vec::new();
    let mut valid = true;
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}.{index}");
        match check_question(item, &item_path, problems) {
            Some(question) => result.push(question),
            None => valid = false,
        }
    }
    valid.then_some(result)
}

fn validation_reason(problems: &[(String, String)]) -> String {
    problems
        .iter()
        .take(5)
        .map(|(path, message)| format!("{path}: {message}"))
        .collect::<Vec<_>>()
        .join("; ")
}

trait Answer: Sized {
    fn from_value(value: &Value) -> Result<Self, String>;
}

impl Answer for Questions {
    fn from_value(value: &Value) -> Result<Self, String> {
        let Value::Object(fields) = value else {
            return Err("the answer is not a JSON object".to_string());
        };
        let mut problems = Vec::new();
        let questions = match fields.get("questions") {
            None => {
                problems.push(("questions".to_string(), "Field required".to_string()));
                None
            }
            Some(value) => check_questions(value, "questions", &mut problems),
        };
        for key in fields.keys() {
            if key != "questions" {
                problems.push((
                    key.to_string(),
                    "Extra inputs are not permitted".to_string(),
                ));
            }
        }
        if problems.is_empty() {
            Ok(Questions {
                questions: questions.expect("valid questions"),
            })
        } else {
            Err(validation_reason(&problems))
        }
    }
}

impl Answer for Outline {
    fn from_value(value: &Value) -> Result<Self, String> {
        let Value::Object(fields) = value else {
            return Err("the answer is not a JSON object".to_string());
        };
        let mut problems = Vec::new();
        let objective = match fields.get("objective") {
            None => {
                problems.push(("objective".to_string(), "Field required".to_string()));
                None
            }
            Some(value) => check_string(value, "objective", Some(1), Some(4000), &mut problems),
        };
        let specification = match fields.get("specification") {
            None => Some(String::new()),
            Some(value) => check_string(value, "specification", None, Some(60_000), &mut problems),
        };
        let permitted_paths = match fields.get("permitted_paths") {
            None => Some(default_permitted_paths()),
            Some(value) => check_globs(value, "permitted_paths", &mut problems),
        };
        let checks = match fields.get("checks") {
            None => Some(Vec::new()),
            Some(value) => check_string_list(value, "checks", &mut problems),
        };
        let acceptance_criteria = match fields.get("acceptance_criteria") {
            None => Some(Vec::new()),
            Some(value) => check_string_list(value, "acceptance_criteria", &mut problems),
        };
        for key in fields.keys() {
            if !matches!(
                key.as_str(),
                "objective"
                    | "specification"
                    | "permitted_paths"
                    | "checks"
                    | "acceptance_criteria"
            ) {
                problems.push((
                    key.to_string(),
                    "Extra inputs are not permitted".to_string(),
                ));
            }
        }
        if problems.is_empty() {
            Ok(Outline {
                objective: objective.expect("valid objective"),
                specification: specification.expect("valid specification"),
                permitted_paths: permitted_paths.expect("valid permitted paths"),
                checks: checks.expect("valid checks"),
                acceptance_criteria: acceptance_criteria.expect("valid acceptance criteria"),
            })
        } else {
            Err(validation_reason(&problems))
        }
    }
}

struct PythonJson {
    chars: Vec<char>,
    index: usize,
}

impl PythonJson {
    fn new(text: &str) -> Self {
        PythonJson {
            chars: text.chars().collect(),
            index: 0,
        }
    }

    fn fail(&self, message: &str, position: usize) -> String {
        let mut line = 1usize;
        let mut last_newline: Option<usize> = None;
        for (index, ch) in self
            .chars
            .iter()
            .enumerate()
            .take(position.min(self.chars.len()))
        {
            if *ch == '\n' {
                line += 1;
                last_newline = Some(index);
            }
        }
        let column = match last_newline {
            Some(index) => position - index,
            None => position + 1,
        };
        format!("{message}: line {line} column {column} (char {position})")
    }

    fn skip_space(&mut self) {
        while self.index < self.chars.len()
            && matches!(self.chars[self.index], ' ' | '\t' | '\n' | '\r')
        {
            self.index += 1;
        }
    }

    fn is_digit(ch: char) -> bool {
        ch.is_ascii_digit()
    }

    fn parse(mut self) -> String {
        let result = self.parse_value();
        if let Err(error) = result {
            return error;
        }
        self.skip_space();
        if self.index < self.chars.len() {
            return self.fail("Extra data", self.index);
        }
        // The reference raises a decoding error here; this is only a fallback for texts serde_json rejected.
        self.fail("Expecting value", self.index)
    }

    fn parse_value(&mut self) -> Result<(), String> {
        self.skip_space();
        let Some(ch) = self.chars.get(self.index).copied() else {
            return Err(self.fail("Expecting value", self.index));
        };
        match ch {
            '"' => self.parse_string(),
            '{' => self.parse_object(),
            '[' => self.parse_array(),
            't' => self.parse_literal("true"),
            'f' => self.parse_literal("false"),
            'n' => self.parse_literal("null"),
            '-' | '0'..='9' => self.parse_number(),
            _ => Err(self.fail("Expecting value", self.index)),
        }
    }

    fn parse_literal(&mut self, literal: &str) -> Result<(), String> {
        let start = self.index;
        let expected: Vec<char> = literal.chars().collect();
        if self.chars.len() - self.index >= expected.len()
            && self.chars[self.index..self.index + expected.len()] == expected[..]
        {
            self.index += expected.len();
            Ok(())
        } else {
            Err(self.fail("Expecting value", start))
        }
    }

    fn parse_number(&mut self) -> Result<(), String> {
        let start = self.index;
        if self.chars.get(self.index) == Some(&'-') {
            self.index += 1;
        }
        match self.chars.get(self.index).copied() {
            Some('0') => self.index += 1,
            Some(ch) if ('1'..='9').contains(&ch) => {
                self.index += 1;
                while self
                    .chars
                    .get(self.index)
                    .is_some_and(|ch| Self::is_digit(*ch))
                {
                    self.index += 1;
                }
            }
            _ => return Err(self.fail("Expecting value", start)),
        }
        if self.chars.get(self.index) == Some(&'.')
            && self
                .chars
                .get(self.index + 1)
                .is_some_and(|ch| Self::is_digit(*ch))
        {
            self.index += 2;
            while self
                .chars
                .get(self.index)
                .is_some_and(|ch| Self::is_digit(*ch))
            {
                self.index += 1;
            }
        }
        if matches!(self.chars.get(self.index), Some('e' | 'E')) {
            let mut probe = self.index + 1;
            if matches!(self.chars.get(probe), Some('+' | '-')) {
                probe += 1;
            }
            if self.chars.get(probe).is_some_and(|ch| Self::is_digit(*ch)) {
                probe += 1;
                while self.chars.get(probe).is_some_and(|ch| Self::is_digit(*ch)) {
                    probe += 1;
                }
                self.index = probe;
            }
        }
        Ok(())
    }

    fn parse_string(&mut self) -> Result<(), String> {
        let start = self.index;
        self.index += 1;
        loop {
            let Some(ch) = self.chars.get(self.index).copied() else {
                return Err(self.fail("Unterminated string starting at", start));
            };
            match ch {
                '"' => {
                    self.index += 1;
                    return Ok(());
                }
                '\\' => {
                    let slash = self.index;
                    self.index += 1;
                    let Some(escape) = self.chars.get(self.index).copied() else {
                        return Err(self.fail("Unterminated string starting at", start));
                    };
                    match escape {
                        '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => {
                            self.index += 1;
                        }
                        'u' => {
                            let u_index = self.index;
                            if self.chars.len() < u_index + 5 {
                                return Err(self.fail("Invalid \\uXXXX escape", u_index));
                            }
                            for offset in 1..=4 {
                                if !self.chars[u_index + offset].is_ascii_hexdigit() {
                                    return Err(self.fail("Invalid \\uXXXX escape", u_index));
                                }
                            }
                            self.index = u_index + 5;
                        }
                        _ => return Err(self.fail("Invalid \\escape", slash)),
                    }
                }
                ch if (ch as u32) < 0x20 => {
                    return Err(self.fail("Invalid control character at", self.index));
                }
                _ => self.index += 1,
            }
        }
    }

    fn parse_object(&mut self) -> Result<(), String> {
        self.index += 1;
        self.skip_space();
        if self.chars.get(self.index) == Some(&'}') {
            self.index += 1;
            return Ok(());
        }
        loop {
            self.skip_space();
            if self.chars.get(self.index) != Some(&'"') {
                return Err(self.fail(
                    "Expecting property name enclosed in double quotes",
                    self.index,
                ));
            }
            self.parse_string()?;
            self.skip_space();
            if self.chars.get(self.index) != Some(&':') {
                return Err(self.fail("Expecting ':' delimiter", self.index));
            }
            self.index += 1;
            self.parse_value()?;
            self.skip_space();
            match self.chars.get(self.index).copied() {
                Some('}') => {
                    self.index += 1;
                    return Ok(());
                }
                Some(',') => {
                    let comma = self.index;
                    self.index += 1;
                    self.skip_space();
                    if self.chars.get(self.index) == Some(&'}') {
                        return Err(self.fail("Illegal trailing comma before end of object", comma));
                    }
                }
                _ => return Err(self.fail("Expecting ',' delimiter", self.index)),
            }
        }
    }

    fn parse_array(&mut self) -> Result<(), String> {
        self.index += 1;
        self.skip_space();
        if self.chars.get(self.index) == Some(&']') {
            self.index += 1;
            return Ok(());
        }
        loop {
            self.parse_value()?;
            self.skip_space();
            match self.chars.get(self.index).copied() {
                Some(']') => {
                    self.index += 1;
                    return Ok(());
                }
                Some(',') => {
                    let comma = self.index;
                    self.index += 1;
                    self.skip_space();
                    if self.chars.get(self.index) == Some(&']') {
                        return Err(self.fail("Illegal trailing comma before end of array", comma));
                    }
                }
                _ => return Err(self.fail("Expecting ',' delimiter", self.index)),
            }
        }
    }
}

fn json_reason(text: &str) -> String {
    PythonJson::new(text).parse()
}

fn parse_answer<T: Answer>(text: &str) -> Result<T, String> {
    let value: Value = serde_json::from_str(text).map_err(|_| json_reason(text))?;
    if !value.is_object() {
        return Err("the answer is not a JSON object".to_string());
    }
    T::from_value(&value)
}

async fn form<A, T>(ask: &mut A, base: String, schema: &Value) -> Result<T, FormError<A::Error>>
where
    A: Ask,
    T: Answer,
{
    let mut prompt = base.clone();
    for attempt in 0..ATTEMPTS {
        let text = ask.ask(&prompt, schema).await.map_err(FormError::Ask)?;
        match parse_answer::<T>(&text) {
            Ok(value) => return Ok(value),
            Err(reason) => {
                let reason = redact(&reason);
                if attempt + 1 == ATTEMPTS {
                    return Err(FormError::Outline(OutlineError(format!(
                        "the model gave no usable answer: {reason}"
                    ))));
                }
                prompt = format!("{base}\n\nYour last answer could not be used: {reason}");
            }
        }
    }
    Err(FormError::Outline(OutlineError(
        "the model gave no answer".to_string(),
    )))
}

/// What is still open, at most AT_ONCE. The prompt consists of ASKING, "The project:" with `project`, and the talk
/// (`said`), without keys (`redact`). The answer is a JSON object as in QUESTIONS.
///
/// An answer that is no such object is asked for again, with the same prompt and "Your last answer could not be used:
/// <why>" at its end, ATTEMPTS times in all; then OutlineError. Questions that were already answered, word for word,
/// are left out.
pub async fn questions<A: Ask>(
    ask: &mut A,
    project: &str,
    talk: &Talk,
) -> Result<Vec<Question>, FormError<A::Error>> {
    let prompt = redact(&format!(
        "{ASKING}\n\nThe project:\n{project}\n\n{}",
        said(talk)
    ));
    let form: Questions = form(ask, prompt, &QUESTIONS).await?;
    let answered: HashSet<&str> = talk
        .answers
        .iter()
        .map(|(question, _)| question.as_str())
        .collect();
    Ok(form
        .questions
        .into_iter()
        .filter(|item| !answered.contains(item.question.as_str()))
        .take(AT_ONCE)
        .collect())
}

/// The job as text, in the same way with WRITING and OUTLINE. An empty list of paths becomes ["**"], and empty
/// commands and criteria are left out. What `Outline` refuses is asked for again as well.
pub async fn write<A: Ask>(
    ask: &mut A,
    project: &str,
    talk: &Talk,
) -> Result<Outline, FormError<A::Error>> {
    let prompt = redact(&format!(
        "{WRITING}\n\nThe project:\n{project}\n\n{}",
        said(talk)
    ));
    let answer: Outline = form(ask, prompt, &OUTLINE).await?;
    Ok(Outline {
        objective: answer.objective,
        specification: answer.specification,
        permitted_paths: if answer.permitted_paths.is_empty() {
            vec!["**".to_string()]
        } else {
            answer.permitted_paths
        },
        checks: answer
            .checks
            .into_iter()
            .filter(|command| !command.trim().is_empty())
            .collect(),
        acceptance_criteria: answer
            .acceptance_criteria
            .into_iter()
            .filter(|item| !item.trim().is_empty())
            .collect(),
    })
}

fn casefold_eq(text: &str, expected: &str) -> bool {
    text.to_lowercase().replace('\u{17f}', "s") == expected
}

/// The whole talk: up to ROUNDS rounds of questions, until none is left, then the outline, until the person agrees.
///
/// - Before the first question the person is told: "A few questions, then I work alone. Enter accepts the suggestion."
/// - Each question is asked with its suggestion. An answer that is empty, because there was no suggestion either, is
///   not remembered. If the person answers "go", in any case of letters, no more questions are asked.
/// - The outline is shown with `person.show`. Then the person is asked "Enter starts the work; or say what to change;
///   or type stop". Nothing: this outline is the result. "stop", in any case of letters: None. Anything else is
///   remembered in `talk.remarks`, and the outline is written again.
pub async fn hold<A: Ask, P: Person>(
    person: &mut P,
    ask: &mut A,
    project: &str,
    wish: &str,
) -> Result<Option<Outline>, FormError<A::Error>> {
    let mut talk = Talk {
        wish: wish.to_string(),
        ..Default::default()
    };
    let mut told = false;
    let mut done = false;
    for _ in 0..ROUNDS {
        if done {
            break;
        }
        let found = questions(ask, project, &talk).await?;
        if found.is_empty() {
            break;
        }
        if !told {
            person.say("A few questions, then I work alone. Enter accepts the suggestion.");
            told = true;
        }
        for question in found {
            let answer = person.ask(&question.question, &question.suggestion);
            if casefold_eq(&answer, "go") {
                done = true;
                break;
            }
            if !answer.is_empty() {
                talk.answers.push((question.question, answer));
            }
        }
    }
    loop {
        let outline = write(ask, project, &talk).await?;
        person.show(&outline);
        let answer = person.ask(
            "Enter starts the work; or say what to change; or type stop",
            "",
        );
        if answer.is_empty() {
            return Ok(Some(outline));
        }
        if casefold_eq(&answer, "stop") {
            return Ok(None);
        }
        talk.remarks.push(answer);
    }
}

/// The talk as text: "The person wants:" with the wish; "Questions and answers:" with "- <question>" and below it
/// "  <answer>" for each; "The person said about your last text:" with "- <remark>" for each. Parts without content are
/// left out.
fn said(talk: &Talk) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !talk.wish.is_empty() {
        parts.push(format!("The person wants:\n{}", talk.wish));
    }
    if !talk.answers.is_empty() {
        let lines: Vec<String> = talk
            .answers
            .iter()
            .map(|(question, answer)| format!("- {question}\n  {answer}"))
            .collect();
        parts.push(format!("Questions and answers:\n{}", lines.join("\n")));
    }
    if !talk.remarks.is_empty() {
        let lines: Vec<String> = talk
            .remarks
            .iter()
            .map(|remark| format!("- {remark}"))
            .collect();
        parts.push(format!(
            "The person said about your last text:\n{}",
            lines.join("\n")
        ));
    }
    parts.join("\n\n")
}

/// The part of a `TaskContract` that the outline says: objective, specification, permitted_paths, validation (one
/// entry {"run": command} for each check) and acceptance_criteria.
pub fn contract_fields(outline: &Outline) -> Value {
    let validation: Vec<Value> = outline
        .checks
        .iter()
        .map(|command| json!({"run": command}))
        .collect();
    json!({
        "objective": outline.objective,
        "specification": outline.specification,
        "permitted_paths": outline.permitted_paths,
        "validation": validation,
        "acceptance_criteria": outline.acceptance_criteria,
    })
}
