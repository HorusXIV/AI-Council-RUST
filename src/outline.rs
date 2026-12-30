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

use crate::models::{self, Invalid, RepoGlob, relative_glob};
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
    }

    deserializer.deserialize_any(StringVisitor)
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
        return Err(de::Error::custom(
            "String should have at least 1 character",
        ));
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
    PyList::<String>::deserialize(deserializer).map(|list| list.0)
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
        .filter(|name| {
            !shown.contains(name)
                && !LOCKS.contains_key(basename(name))
        })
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

fn normalize_path(path: &str) -> String {
    let mut out = String::new();
    let mut chars = path.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '[' {
            let mut number = String::new();
            while let Some(next) = chars.next() {
                if next == ']' {
                    break;
                }
                number.push(next);
            }
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(&number);
        } else if ch == '.' {
            if !out.is_empty() && !out.ends_with('.') {
                out.push('.');
            }
        } else {
            out.push(ch);
        }
    }
    out.trim_start_matches('.').to_string()
}

fn why(error: &Invalid) -> String {
    let reason = error.reason.as_str();
    if let Some(field) = reason
        .strip_prefix("missing field `")
        .and_then(|rest| rest.split('`').next())
    {
        let path = normalize_path(&error.path);
        let location = if path.is_empty() {
            field.to_string()
        } else {
            format!("{path}.{field}")
        };
        return format!("{location}: Field required");
    }
    if let Some(field) = reason
        .strip_prefix("unknown field `")
        .and_then(|rest| rest.split('`').next())
    {
        let path = normalize_path(&error.path);
        let location = if path.is_empty() {
            field.to_string()
        } else {
            format!("{path}.{field}")
        };
        return format!("{location}: Extra inputs are not permitted");
    }
    let path = normalize_path(&error.path);
    if path.is_empty() {
        reason.to_string()
    } else {
        format!("{path}: {reason}")
    }
}

fn json_reason(text: &str, error: &serde_json::Error) -> String {
    let full = error.to_string();
    let detail = match full.rfind(" at line ") {
        Some(index) => &full[..index],
        None => full.as_str(),
    };
    let (message, bump) = if detail.starts_with("EOF while parsing an object") {
        ("Expecting property name enclosed in double quotes", 1)
    } else if detail.starts_with("EOF while parsing a list")
        || detail.starts_with("EOF while parsing a value")
    {
        ("Expecting value", 1)
    } else if detail.starts_with("EOF while parsing a string") {
        ("Unterminated string starting at", 0)
    } else if detail.starts_with("expected value") {
        ("Expecting value", 0)
    } else if detail.starts_with("key must be a string") {
        ("Expecting property name enclosed in double quotes", 0)
    } else if detail.starts_with("trailing characters") {
        ("Extra data", 0)
    } else if detail.starts_with("trailing comma") {
        ("Illegal trailing comma before end of object", 0)
    } else if detail.starts_with("invalid escape") {
        ("Invalid \\escape", 0)
    } else if detail.starts_with("control character") {
        ("Invalid control character", 0)
    } else {
        (detail, 0)
    };
    let line = error.line();
    let mut column = error.column();
    if column > 0 || bump == 0 {
        column += bump;
    } else {
        column = 1;
    }
    let mut current_line = 1;
    let mut line_start = 0;
    if line > 1 {
        for (index, ch) in text.chars().enumerate() {
            if ch == '\n' {
                current_line += 1;
                line_start = index + 1;
                if current_line == line {
                    break;
                }
            }
        }
    }
    let position = line_start + column.saturating_sub(1);
    format!("{message}: line {line} column {column} (char {position})")
}

fn parse_answer<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| json_reason(text, &error))?;
    if !value.is_object() {
        return Err("the answer is not a JSON object".to_string());
    }
    models::parse::<T>(value).map_err(|error| why(&error))
}

async fn form<A, T>(
    ask: &mut A,
    base: String,
    schema: &Value,
) -> Result<T, FormError<A::Error>>
where
    A: Ask,
    T: serde::de::DeserializeOwned,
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
        let answer = person.ask("Enter starts the work; or say what to change; or type stop", "");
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
