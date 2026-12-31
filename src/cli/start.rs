//! Python module: `cli/start.py`.
//!
//! `ai-council start`: the talk in the terminal before the office works alone, and what it remembers of a project.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::str::FromStr;
use std::time::Instant;

use async_trait::async_trait;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

use crate::cli::documents::{DocumentsError, clean, planet_express};
use crate::config::Settings;
use crate::db::{Database, DbError};
use crate::direct::{AskOptions, Direct, DirectError, Heard};
use crate::models::{DataPolicy, new_id};
use crate::outline::{
    Ask, FormError, MAX_REFERENCE, Outline, OutlineError, Person, hold, overview,
};
use crate::references::{self, INSIDE, ReferenceError};
use crate::security::tools::{ToolsRefused, check_tools, search_path};
use crate::workspace::{GitError, WorkspaceError, Workspaces};

pub const MAX_TOKENS: usize = 30_000; // of one answer, in which the model also thinks
pub const PROGRAMS: &[&str] = &[
    // that languages need for tests and builds
    "python3", "uv", "pytest", "ruff", "mypy", "node", "npm", "tsc", "cargo", "ghc", "cabal", "go", "java",
    "mvn", "gradle", "dotnet", "gcc", "g++", "clang", "cmake", "make", "just", "ruby", "php", "swift", "zig",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChoiceResult {
    Branch,
    Github,
    Later,
}

impl ChoiceResult {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChoiceResult::Branch => "branch",
            ChoiceResult::Github => "github",
            ChoiceResult::Later => "later",
        }
    }
}

impl fmt::Display for ChoiceResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ChoiceResult {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "branch" => Ok(ChoiceResult::Branch),
            "github" => Ok(ChoiceResult::Github),
            "later" => Ok(ChoiceResult::Later),
            _ => Err("Input should be 'branch', 'github' or 'later'".to_string()),
        }
    }
}

impl PartialEq<&str> for ChoiceResult {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<str> for ChoiceResult {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl Serialize for ChoiceResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ChoiceResult {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(de::Error::custom)
    }
}

/// What the person decided about a project once and for all its jobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choices {
    pub data: DataPolicy,
    pub result: ChoiceResult,
    #[serde(default)]
    pub copilot: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Documents(#[from] DocumentsError),
    #[error(transparent)]
    Outline(#[from] OutlineError),
    #[error(transparent)]
    Direct(#[from] DirectError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Reference(#[from] ReferenceError),
}

struct TerminalState {
    answers: VecDeque<String>,
    output: String,
    interactive: bool,
}

/// The person at the terminal. What a model wrote is shown as it is, never as markup or control characters.
#[derive(Clone)]
pub struct Terminal {
    state: Rc<RefCell<TerminalState>>,
}

impl Terminal {
    /// A terminal whose answers and output are values, so tests can play the person.
    pub fn new<I, S>(answers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Terminal {
            state: Rc::new(RefCell::new(TerminalState {
                answers: answers.into_iter().map(Into::into).collect(),
                output: String::new(),
                interactive: false,
            })),
        }
    }

    /// A terminal that reads the person's answers from standard input and writes to standard output.
    pub fn interactive() -> Self {
        Terminal {
            state: Rc::new(RefCell::new(TerminalState {
                answers: VecDeque::new(),
                output: String::new(),
                interactive: true,
            })),
        }
    }

    pub fn output(&self) -> String {
        self.state.borrow().output.clone()
    }

    fn emit(&self, text: &str) {
        let mut state = self.state.borrow_mut();
        state.output.push_str(text);
        if state.interactive {
            let mut out = io::stdout().lock();
            let _ = out.write_all(text.as_bytes());
            let _ = out.flush();
        }
    }

    pub fn say(&self, text: &str) {
        self.emit(&format!("{}\n", clean(text)));
    }

    pub fn ask(&self, question: &str, suggestion: &str) -> String {
        self.emit(&format!("\n{}\n", clean(question)));
        if !suggestion.is_empty() {
            self.emit(&format!("Enter: {}\n", clean(suggestion)));
        }
        self.emit("> ");
        let interactive = self.state.borrow().interactive;
        let raw = if interactive {
            let mut line = String::new();
            match io::stdin().read_line(&mut line) {
                Ok(0) => {
                    eprintln!("EOFError: EOF when reading a line");
                    std::process::exit(1);
                }
                Ok(_) => line.trim_end_matches(['\n', '\r']).to_string(),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
        } else {
            self.emit("\n");
            let mut state = self.state.borrow_mut();
            state
                .answers
                .pop_front()
                .expect("the person has an answer")
        };
        let trimmed = py_strip(&raw);
        if trimmed.is_empty() {
            suggestion.to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Shows that the model is still at it: an outline can take minutes when many use Planet Express.
    pub fn waiting(&self) -> Waiting {
        self.say("One moment ...");
        Waiting {
            terminal: self.clone(),
            started: Instant::now(),
        }
    }

    pub fn show(&self, outline: &Outline) {
        self.emit(&format!("\n{}\n", clean(&outline.objective)));
        self.emit(&format!("\n{}\n", clean(&outline.specification)));
        let nothing = vec!["nothing: this project has no checks that the office knows".to_string()];
        let checks: &[String] = if outline.checks.is_empty() {
            &nothing
        } else {
            &outline.checks
        };
        for (heading, lines) in [
            ("May be changed", outline.permitted_paths.as_slice()),
            ("Checked with", checks),
            ("It is right if", outline.acceptance_criteria.as_slice()),
        ] {
            if !lines.is_empty() {
                self.emit(&format!("\n{heading}:\n"));
                let shown = lines
                    .iter()
                    .map(|line| format!("- {}", clean(line)))
                    .collect::<Vec<_>>()
                    .join("\n");
                self.emit(&format!("{shown}\n"));
            }
        }
    }
}

impl Person for Terminal {
    fn say(&mut self, text: &str) {
        Terminal::say(self, text);
    }

    fn ask(&mut self, question: &str, suggestion: &str) -> String {
        Terminal::ask(self, question, suggestion)
    }

    fn show(&mut self, outline: &Outline) {
        Terminal::show(self, outline);
    }
}

/// The status of the model while the person waits.
pub struct Waiting {
    terminal: Terminal,
    started: Instant,
}

impl Waiting {
    fn status(&self, characters: usize) -> String {
        let words = characters / 6;
        format!(
            "{:.0} s, about {words} words thought and written",
            self.started.elapsed().as_secs_f64()
        )
    }

    pub fn heard(&self, characters: usize) {
        self.terminal.emit(&format!("{}\n", self.status(characters)));
    }

    pub fn listener(&self) -> Heard {
        let terminal = self.terminal.clone();
        let started = self.started;
        Box::new(move |characters: usize| {
            let words = characters / 6;
            terminal.emit(&format!(
                "{:.0} s, about {words} words thought and written\n",
                started.elapsed().as_secs_f64()
            ));
        })
    }
}

fn py_strip(text: &str) -> &str {
    fn space(ch: char) -> bool {
        ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
    }
    let start = text
        .char_indices()
        .find(|(_, ch)| !space(*ch))
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    let rest = &text[start..];
    let end = rest
        .char_indices()
        .rev()
        .find(|(_, ch)| !space(*ch))
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(0);
    &rest[..end]
}

fn casefold_eq(text: &str, expected: &str) -> bool {
    text.to_lowercase().replace('\u{17f}', "s") == expected
}

/// Asked once for each project, because only the person can decide it.
pub fn choices(
    db: &Database,
    source: &Path,
    person: &mut dyn Person,
    again: bool,
) -> Result<Choices, StartError> {
    let flag = format!("project:{}", source.display());
    if let Some(known) = db.flag(&flag)? {
        if !known.is_empty() && !again {
            return Ok(serde_json::from_str(&known)?);
        }
    }
    let seniors = choose(
        person,
        "Who may see the code of this project?",
        &[
            "FHNW, and also Claude, Codex and Gemini, which plan, help and review",
            "only FHNW",
        ],
    );
    let mut ways = vec![
        "a new branch in this repository",
        "nothing; I take it myself with `ai-council deliver`",
    ];
    if seniors == 1 {
        ways.push("a pull request on GitHub, which a senior agent may merge");
    }
    let way = choose(
        person,
        "What happens with the result when everything is done?",
        &ways,
    );
    let found = Choices {
        data: if seniors == 1 {
            DataPolicy::ExternalAllowed
        } else {
            DataPolicy::LocalOnly
        },
        result: match way {
            1 => ChoiceResult::Branch,
            2 => ChoiceResult::Later,
            3 => ChoiceResult::Github,
            other => panic!("unexpected choice {other}"),
        },
        copilot: way == 3
            && choose(
                person,
                "Shall GitHub Copilot review it first?",
                &["no", "yes"],
            ) == 2,
    };
    let stored = serde_json::to_string(&found)?;
    db.set_flag(&flag, Some(&stored))?;
    person.say("I remember this for the project. `ai-council start --ask-again` asks once more.");
    Ok(found)
}

/// `_choose` in the reference.
pub fn choose<S: AsRef<str>>(person: &mut dyn Person, question: &str, options: &[S]) -> usize {
    let text = std::iter::once(question.to_string())
        .chain(
            options
                .iter()
                .enumerate()
                .map(|(index, option)| format!("  {}  {}", index + 1, option.as_ref())),
        )
        .collect::<Vec<_>>()
        .join("\n");
    loop {
        let said = person.ask(&text, "");
        let valid = said
            .parse::<usize>()
            .ok()
            .filter(|number| (1..=options.len()).contains(number))
            .filter(|number| number.to_string() == said);
        if let Some(number) = valid {
            return number;
        }
        person.say(&format!("Please type a number from 1 to {}.", options.len()));
    }
}

/// The virtual environment of the project, if the sandboxes may see it.
pub fn environment(source: &Path) -> Vec<PathBuf> {
    environment_with(source, |folder| check_tools(folder, None))
}

/// Same as [`environment`] with the check as a parameter, like patching `check_tools` in the reference tests.
pub fn environment_with<F>(source: &Path, check: F) -> Vec<PathBuf>
where
    F: FnOnce(&Path) -> Result<PathBuf, ToolsRefused>,
{
    let folder = source.join(".venv");
    if !folder.join("bin").is_dir() {
        return Vec::new();
    }
    match check(&folder) {
        Ok(path) => vec![path],
        Err(ToolsRefused(_)) => Vec::new(),
    }
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn which(program: &str, path: &str) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    for folder in path.split(':') {
        if !seen.insert(folder.to_string()) {
            continue;
        }
        let candidate = PathBuf::from(folder).join(program);
        if executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// The last commit, and what the model is told about the project and the folders `near` it. Of the project, only
/// what is committed is looked at, in a clone, as in every job.
pub async fn look(
    settings: &Settings,
    source: &Path,
    tools: &[String],
    near: &[PathBuf],
) -> Result<(String, String), StartError> {
    let workspaces = Workspaces::new(settings.worktrees());
    let name = new_id("j");
    let outcome: Result<(String, String), StartError> = async {
        let commit = workspaces.create(&name, source).await?;
        let checkout = workspaces.checkout(&name, "read-talk", &commit).await?;
        let mut files = overview(&checkout, None, None, None)?;
        let shelf = references::place(&settings.worktrees(), &name);
        for taken in references::take(near, &shelf, &settings.state()).await? {
            let inside = format!("{INSIDE}/{}/", taken.name);
            let title = format!(
                "Files of {inside}, which is not part of the project. The team can read and run it, but the checks and tests of the project have to work without it, so they compare with results of it that were kept:"
            );
            files.push_str("\n\n");
            files.push_str(&overview(
                &shelf.join(&taken.name),
                Some(&inside),
                Some(&title),
                Some(MAX_REFERENCE / near.len()),
            )?);
        }
        let mut paths = search_path(tools);
        paths.push("/usr/local/bin".to_string());
        paths.push("/usr/bin".to_string());
        let path = paths.join(":");
        let there = PROGRAMS
            .iter()
            .copied()
            .filter(|program| which(program, &path).is_some())
            .collect::<Vec<_>>();
        let mut text = format!(
            "{files}\n\nPrograms that checks can use: {}",
            if there.is_empty() {
                "only the shell".to_string()
            } else {
                there.join(", ")
            }
        );
        if settings.packages.enabled {
            text.push_str(
                "\nThe team and the checks can download dependencies from the official registries of packages.",
            );
        }
        Ok((commit, text))
    }
    .await;
    workspaces.discard(&name);
    outcome
}

struct TalkAsk {
    direct: Rc<Direct>,
    model: String,
    person: Terminal,
}

#[async_trait(?Send)]
impl Ask for TalkAsk {
    type Error = DirectError;

    async fn ask(&mut self, prompt: &str, schema: &serde_json::Value) -> Result<String, DirectError> {
        loop {
            let waiting = self.person.waiting();
            let heard = waiting.listener();
            let outcome = self
                .direct
                .ask(
                    &self.model,
                    serde_json::Value::String(prompt.to_string()),
                    AskOptions {
                        schema: Some(schema.clone()),
                        max_tokens: MAX_TOKENS,
                        effort: Some("low".to_string()),
                        heard: Some(heard),
                    },
                )
                .await;
            match outcome {
                Ok(answer) => return Ok(answer),
                Err(error) => {
                    let said = self.person.ask(
                        &format!(
                            "The model does not answer: {error}. Enter tries again; or type stop"
                        ),
                        "",
                    );
                    if casefold_eq(&said, "stop") {
                        return Err(error);
                    }
                }
            }
        }
    }
}

/// What the office shall do, or None if the person wants to stop. Asks a model of FHNW, which costs nothing.
pub async fn talk(
    settings: &Settings,
    db: &Rc<Database>,
    project: &str,
    person: &mut Terminal,
    wish: &str,
) -> Result<Option<Outline>, StartError> {
    let (direct, provider, why_not) = planet_express(settings, db, "models")?;
    let (Some(direct), Some(provider)) = (direct, provider) else {
        return Err(OutlineError(format!(
            "nobody can ask the questions: {why_not}"
        ))
        .into());
    };
    let model = provider
        .models
        .first()
        .cloned()
        .expect("planet_express found a model");
    let mut actor = person.clone();
    let mut asker = TalkAsk {
        direct: Rc::clone(&direct),
        model,
        person: person.clone(),
    };
    let outcome = hold(&mut actor, &mut asker, project, wish).await;
    direct.aclose().await;
    match outcome {
        Ok(found) => Ok(found),
        Err(FormError::Outline(error)) => Err(StartError::Outline(error)),
        Err(FormError::Ask(error)) => Err(StartError::Direct(error)),
    }
}
