//! Python module: `cli/main.py`.
//!
//! The `ai-council` command. Commands change the database and then wake the orchestrator, if one is running.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::LazyLock;

use serde_json::{json, Map, Value};

use crate::adapters::allowances::{self, Allowances, Unreadable};
use crate::adapters::registry::default_adapters;
use crate::adapters::written::{sign_in, supported};
use crate::benchmark::results::{compare, read as read_results};
use crate::benchmark::runner::{Benchmark, BenchmarkOptions, RunnerError, SETUPS};
use crate::benchmark::tasks::{self as bench_tasks, BenchTask};
use crate::cli::doctor::examine;
use crate::cli::start::{self as start_cli, Terminal, choices, environment, look, talk, ChoiceResult};
use crate::cli::views::{self, ViewError};
use crate::cli::{documents, office};
use crate::config::{self, ConfigError, Settings};
use crate::control::Control;
use crate::db::{Database, DbError};
use crate::direct::DirectError;
use crate::github::GitHub;
use crate::models::{self, DataPolicy, Invalid, JobState, MessageType, TaskGraph, now};
use crate::orchestrator::delivery;
use crate::orchestrator::office::{is_open, wake, OfficeError, Orchestrator, KILL, PAUSED};
use crate::orchestrator::pull_requests::{PullError, Pulls};
use crate::orchestrator::store::{job_from, StoreError, TaskStore};
use crate::outline::{contract_fields, OutlineError};
use crate::references::{check_reference, place, take, ReferenceError, ReferenceRefused};
use crate::remote;
use crate::report::{self, ReportError};
use crate::security::policy::Reach;
use crate::security::tools::{check_tools, toolchains, ToolsRefused};
use crate::web::server::{access_key, address, Page, NAME};
use crate::workspace::{GitError, SourceError, WorkspaceError, Workspaces};

/// A mistake in how the command was used. Caught in `main` and printed as `Error: ...`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UsageError(pub String);

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error(transparent)]
    Usage(#[from] UsageError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    View(#[from] ViewError),
    #[error(transparent)]
    Documents(#[from] documents::DocumentsError),
    #[error(transparent)]
    Start(#[from] start_cli::StartError),
    #[error(transparent)]
    Doctor(#[from] crate::cli::doctor::DoctorError),
    #[error(transparent)]
    Watch(#[from] office::WatchError),
    #[error(transparent)]
    Control(#[from] crate::control::ControlError),
    #[error(transparent)]
    Report(#[from] ReportError),
    #[error(transparent)]
    Pull(#[from] PullError),
    #[error(transparent)]
    Reference(#[from] ReferenceError),
    #[error(transparent)]
    ReferenceRefused(#[from] ReferenceRefused),
    #[error(transparent)]
    Outline(#[from] OutlineError),
    #[error(transparent)]
    Direct(#[from] DirectError),
    #[error(transparent)]
    Invalid(#[from] Invalid),
    #[error(transparent)]
    Tools(#[from] ToolsRefused),
    #[error(transparent)]
    Runner(#[from] RunnerError),
    #[error(transparent)]
    Office(#[from] OfficeError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

impl From<String> for CliError {
    fn from(error: String) -> Self {
        CliError::Other(error)
    }
}

fn write_stdout(text: &str) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

fn print_line(text: &str) {
    write_stdout(&format!("{text}\n"));
}

/// Writes to standard output, treating a closed pipe as done instead of as an error.
struct OutWriter;

impl Write for OutWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut out = io::stdout().lock();
        match out.write(buf) {
            Ok(written) => Ok(written),
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(buf.len()),
            Err(error) => Err(error),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut out = io::stdout().lock();
        match out.flush() {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Err(error) => Err(error),
        }
    }
}

static HELP: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("help.json")).expect("read the captured help texts")
});

fn help_text(key: &str) -> &'static str {
    HELP.get(key).map(String::as_str).unwrap_or("")
}

fn usage_of(key: &str) -> String {
    help_text(key)
        .split("\n\n")
        .next()
        .unwrap_or("")
        .to_string()
}

struct ParseExit {
    code: i32,
    stdout: Option<String>,
    stderr: Option<String>,
}

type ParseResult<T> = Result<T, ParseExit>;

fn help_exit(key: &str) -> ParseExit {
    ParseExit {
        code: 0,
        stdout: Some(help_text(key).to_string()),
        stderr: None,
    }
}

fn error_exit(key: &str, prefix: &str, message: &str) -> ParseExit {
    ParseExit {
        code: 2,
        stdout: None,
        stderr: Some(format!("{}\n{}: error: {}\n", usage_of(key), prefix, message)),
    }
}

fn repr(value: &str) -> String {
    crate::compat::repr_str(value)
}

fn choices_text(choices: &[&str]) -> String {
    choices
        .iter()
        .map(|choice| repr(choice))
        .collect::<Vec<_>>()
        .join(", ")
}

fn invalid_choice(
    key: &str,
    prefix: &str,
    argument: &str,
    value: &str,
    choices: &[&str],
) -> ParseExit {
    error_exit(
        key,
        prefix,
        &format!(
            "argument {argument}: invalid choice: {} (choose from {})",
            repr(value),
            choices_text(choices)
        ),
    )
}

fn missing_required(key: &str, prefix: &str, names: &[String]) -> ParseExit {
    error_exit(
        key,
        prefix,
        &format!("the following arguments are required: {}", names.join(", ")),
    )
}

/// The parsed options and arguments of one command.
#[derive(Clone, Debug, Default)]
pub struct Args {
    pub command: String,
    pub objective: Option<String>,
    pub repo: Option<PathBuf>,
    pub project: Option<String>,
    pub data: String,
    pub github: Option<bool>,
    pub copilot: Option<bool>,
    pub mode: Option<String>,
    pub spec: Option<PathBuf>,
    pub path: Vec<String>,
    pub check: Vec<String>,
    pub tools: Vec<PathBuf>,
    pub reference: Vec<PathBuf>,
    pub document: Vec<String>,
    pub acceptance: Vec<String>,
    pub r#type: Option<String>,
    pub risk: String,
    pub research: bool,
    pub plan: Option<bool>,
    pub tasks: Option<PathBuf>,
    pub deadline: Option<String>,
    pub submit_only: bool,
    pub wish: Vec<String>,
    pub ask_again: bool,
    pub open: bool,
    pub all: bool,
    pub id: Option<String>,
    pub job: Option<String>,
    pub branch: Option<String>,
    pub push: bool,
    pub since: String,
    pub program: String,
    pub refresh: bool,
    pub action: String,
    pub limit: i64,
    pub to: Option<String>,
    pub task: Option<String>,
    pub reply_to: Option<String>,
    pub message_type: String,
    pub body: String,
    pub files: Vec<PathBuf>,
    pub words: Vec<String>,
    pub question: Vec<String>,
    pub page: Option<i64>,
    pub remove: bool,
    pub setup: Vec<String>,
    pub bench_tasks: Vec<String>,
    pub repeat: i64,
    pub at_once: i64,
    pub report: bool,
    pub provider: Option<String>,
}

impl Args {
    fn defaults(command: &str) -> Self {
        Args {
            command: command.to_string(),
            data: "unset".to_string(),
            risk: "medium".to_string(),
            since: "24h".to_string(),
            message_type: "finding".to_string(),
            limit: if command == "find" { 10 } else { 30 },
            repeat: 1,
            at_once: 8,
            ..Default::default()
        }
    }
}

const COMMANDS: &[&str] = &[
    "init",
    "doctor",
    "run",
    "start",
    "serve",
    "web",
    "office",
    "status",
    "decisions",
    "tasks",
    "deliver",
    "report",
    "agents",
    "login",
    "quota",
    "msg",
    "read",
    "find",
    "ask",
    "documents",
    "benchmark",
    "pause",
    "resume",
    "stop",
    "approve",
    "reject",
    "retry",
    "cancel",
];
const DATA_CHOICES: &[&str] = &["external_allowed", "local_only"];
const TYPE_CHOICES: &[&str] = &["feat", "fix", "refactor", "docs", "test", "chore"];
const RISK_CHOICES: &[&str] = &["low", "medium", "high"];
const LOGIN_CHOICES: &[&str] = &["claude", "codex", "antigravity"];
const MESSAGE_CHOICES: &[&str] = &[
    "question",
    "finding",
    "blocker",
    "decision",
    "review_request",
    "handoff",
    "answer",
];
const MSG_ACTIONS: &[&str] = &["read", "send"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sep {
    None,
    Empty,
    Eq,
}

#[derive(Clone, Copy, Debug)]
struct OptDef {
    strings: &'static [&'static str],
    id: &'static str,
    display: &'static str,
    arity: u8,
}

#[derive(Clone, Debug)]
struct OptMatch {
    def: Option<OptDef>,
    option_string: Option<&'static str>,
    sep: Sep,
    explicit: Option<String>,
}

#[derive(Clone, Copy, Debug)]
enum PosKind {
    One,
    Optional,
    Star,
    Plus,
}

#[derive(Clone, Copy, Debug)]
struct PosSpec {
    id: &'static str,
    display: &'static str,
    kind: PosKind,
}

const HELP_STRINGS: &[&str] = &["-h", "--help"];

fn help_opt() -> OptDef {
    OptDef {
        strings: HELP_STRINGS,
        id: "help",
        display: "-h/--help",
        arity: 0,
    }
}

fn value_opt(name: &'static str) -> OptDef {
    OptDef {
        strings: Box::leak(vec![name].into_boxed_slice()),
        id: name,
        display: name,
        arity: 1,
    }
}

fn flag_opt(name: &'static str, display: &'static str) -> OptDef {
    OptDef {
        strings: Box::leak(vec![name].into_boxed_slice()),
        id: name,
        display,
        arity: 0,
    }
}

fn is_negative_number(token: &str) -> bool {
    let mut chars = token.chars();
    if chars.next() != Some('-') {
        return false;
    }
    match chars.next() {
        Some('.') => chars.next().is_some_and(|ch| ch.is_ascii_digit()),
        Some(ch) => ch.is_ascii_digit(),
        None => false,
    }
}

fn exact_option<'a>(options: &'a [OptDef], name: &str) -> Option<(OptDef, &'static str)> {
    for def in options {
        for string in def.strings {
            if *string == name {
                return Some((*def, *string));
            }
        }
    }
    None
}

fn classify_optional(options: &[OptDef], token: &str) -> Option<Vec<OptMatch>> {
    if token.is_empty() {
        return None;
    }
    let first = token.chars().next().unwrap();
    if first != '-' {
        return None;
    }
    if let Some((def, option_string)) = exact_option(options, token) {
        return Some(vec![OptMatch {
            def: Some(def),
            option_string: Some(option_string),
            sep: Sep::None,
            explicit: None,
        }]);
    }
    if token.chars().count() == 1 {
        return None;
    }
    let (option_prefix, sep, explicit) = match token.split_once('=') {
        Some((name, value)) => (name, Sep::Eq, Some(value.to_string())),
        None => (token, Sep::None, None),
    };
    if let Some((def, option_string)) = exact_option(options, option_prefix) {
        return Some(vec![OptMatch {
            def: Some(def),
            option_string: Some(option_string),
            sep,
            explicit,
        }]);
    }
    let mut result: Vec<OptMatch> = Vec::new();
    if token.starts_with("--") {
        for def in options {
            for string in def.strings {
                if string.starts_with(option_prefix) {
                    result.push(OptMatch {
                        def: Some(*def),
                        option_string: Some(*string),
                        sep,
                        explicit: explicit.clone(),
                    });
                }
            }
        }
        if !result.is_empty() {
            return Some(result);
        }
    } else {
        let split = token
            .char_indices()
            .nth(2)
            .map(|(index, _)| index)
            .unwrap_or(token.len());
        let (short_prefix, short_explicit) = token.split_at(split);
        for def in options {
            for string in def.strings {
                if *string == short_prefix {
                    result.push(OptMatch {
                        def: Some(*def),
                        option_string: Some(*string),
                        sep: Sep::Empty,
                        explicit: Some(short_explicit.to_string()),
                    });
                } else if string.starts_with(option_prefix) {
                    result.push(OptMatch {
                        def: Some(*def),
                        option_string: Some(*string),
                        sep,
                        explicit: explicit.clone(),
                    });
                }
            }
        }
        if !result.is_empty() {
            return Some(result);
        }
    }
    if is_negative_number(token) {
        return None;
    }
    if token.contains(' ') {
        return None;
    }
    Some(vec![OptMatch {
        def: None,
        option_string: None,
        sep: Sep::None,
        explicit: None,
    }])
}

fn parse_int(value: &str, option: &str, key: &str, prefix: &str) -> ParseResult<i64> {
    let invalid = || {
        error_exit(
            key,
            prefix,
            &format!("argument {option}: invalid int value: {}", repr(value)),
        )
    };
    let trimmed = value.trim();
    let (sign, digits) = match trimmed.strip_prefix('+') {
        Some(rest) => ("", rest),
        None => match trimmed.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", trimmed),
        },
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return Err(invalid());
    }
    let mut cleaned = String::with_capacity(sign.len() + digits.len());
    cleaned.push_str(sign);
    for ch in digits.chars() {
        if ch == '_' {
            continue;
        }
        if !ch.is_ascii_digit() {
            return Err(invalid());
        }
        cleaned.push(ch);
    }
    cleaned.parse::<i64>().map_err(|_| invalid())
}

fn ignored_explicit(option: &str, value: &str, key: &str, prefix: &str) -> ParseExit {
    error_exit(
        key,
        prefix,
        &format!("argument {option}: ignored explicit argument {}", repr(value)),
    )
}

struct Scanner<'a, F, P> {
    key: &'a str,
    prefix: &'a str,
    tokens: &'a [String],
    options: Vec<OptDef>,
    positional: Option<PosSpec>,
    required: Vec<(&'static str, &'static str)>,
    pattern: Vec<char>,
    indices: HashMap<usize, Vec<OptMatch>>,
    extras: Vec<String>,
    seen: HashSet<String>,
    on_option: F,
    on_positional: P,
}

impl<'a, F, P> Scanner<'a, F, P>
where
    F: FnMut(&'static str, Option<String>) -> ParseResult<()>,
    P: FnMut(Vec<String>) -> ParseResult<()>,
{
    fn new(
        key: &'a str,
        prefix: &'a str,
        tokens: &'a [String],
        options: Vec<OptDef>,
        positional: Option<PosSpec>,
        required: Vec<(&'static str, &'static str)>,
        on_option: F,
        on_positional: P,
    ) -> Self {
        Scanner {
            key,
            prefix,
            tokens,
            options,
            positional,
            required,
            pattern: vec!['A'; tokens.len()],
            indices: HashMap::new(),
            extras: Vec::new(),
            seen: HashSet::new(),
            on_option,
            on_positional,
        }
    }

    fn scan_pattern(&mut self) {
        let mut i = 0usize;
        while i < self.tokens.len() {
            if self.tokens[i] == "--" {
                self.pattern[i] = '-';
                for j in (i + 1)..self.tokens.len() {
                    self.pattern[j] = 'A';
                }
                break;
            }
            match classify_optional(&self.options, &self.tokens[i]) {
                None => self.pattern[i] = 'A',
                Some(matches) => {
                    self.pattern[i] = 'O';
                    self.indices.insert(i, matches);
                }
            }
            i += 1;
        }
    }

    fn consume_positionals(&mut self, start_index: usize) -> ParseResult<usize> {
        let Some(spec) = self.positional else {
            return Ok(start_index);
        };
        let p = &self.pattern[start_index..];
        let consumed = match spec.kind {
            PosKind::One => {
                let mut i = 0usize;
                while p.get(i) == Some(&'-') {
                    i += 1;
                }
                if p.get(i) != Some(&'A') {
                    return Ok(start_index);
                }
                i += 1;
                while p.get(i) == Some(&'-') {
                    i += 1;
                }
                i
            }
            PosKind::Optional => {
                let mut i = 0usize;
                while p.get(i) == Some(&'-') {
                    i += 1;
                }
                if p.get(i) == Some(&'A') {
                    i += 1;
                }
                while p.get(i) == Some(&'-') {
                    i += 1;
                }
                if i == 0 && p.first() == Some(&'O') {
                    return Ok(start_index);
                }
                i
            }
            PosKind::Star => {
                let mut i = 0usize;
                while matches!(p.get(i), Some(&'A') | Some(&'-')) {
                    i += 1;
                }
                if i == 0 && p.first() == Some(&'O') {
                    return Ok(start_index);
                }
                i
            }
            PosKind::Plus => {
                let mut i = 0usize;
                while p.get(i) == Some(&'-') {
                    i += 1;
                }
                if p.get(i) != Some(&'A') {
                    return Ok(start_index);
                }
                i += 1;
                while matches!(p.get(i), Some(&'A') | Some(&'-')) {
                    i += 1;
                }
                i
            }
        };
        let stop = start_index + consumed;
        let mut args: Vec<String> = self.tokens[start_index..stop].to_vec();
        if self.pattern[start_index..stop].contains(&'-') {
            if let Some(position) = args.iter().position(|arg| arg == "--") {
                args.remove(position);
            }
        }
        self.positional = None;
        self.seen.insert(spec.id.to_string());
        (self.on_positional)(args)?;
        Ok(stop)
    }

    fn consume_optional(&mut self, start_index: usize) -> ParseResult<usize> {
        let matches = self.indices.remove(&start_index).unwrap_or_default();
        if matches.len() > 1 {
            let listed = matches
                .iter()
                .filter_map(|found| found.option_string)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(error_exit(
                self.key,
                self.prefix,
                &format!(
                    "ambiguous option: {} could match {}",
                    self.tokens[start_index], listed
                ),
            ));
        }
        let found = matches.into_iter().next().unwrap();
        let Some(mut def) = found.def else {
            self.extras.push(self.tokens[start_index].clone());
            return Ok(start_index + 1);
        };
        let mut option_string = found.option_string.unwrap();
        let mut sep = found.sep;
        let mut explicit_arg = found.explicit;
        let mut action_tuples: Vec<(OptDef, Vec<String>, &'static str)> = Vec::new();
        let stop;
        loop {
            if let Some(explicit) = explicit_arg.clone() {
                let arg_count = def.arity;
                if arg_count == 0 && !option_string.starts_with("--") && !explicit.is_empty() {
                    if sep == Sep::Eq || explicit.starts_with('-') {
                        return Err(ignored_explicit(
                            def.display,
                            &explicit,
                            self.key,
                            self.prefix,
                        ));
                    }
                    action_tuples.push((def, Vec::new(), option_string));
                    let mut chars = explicit.chars();
                    let first = chars.next().unwrap();
                    let candidate = format!("-{first}");
                    if let Some((next_def, next_string)) =
                        exact_option(&self.options, &candidate)
                    {
                        def = next_def;
                        option_string = next_string;
                        let remainder: String = chars.collect();
                        if remainder.is_empty() {
                            sep = Sep::None;
                            explicit_arg = None;
                        } else if let Some(rest) = remainder.strip_prefix('=') {
                            sep = Sep::Eq;
                            explicit_arg = Some(rest.to_string());
                        } else {
                            sep = Sep::Empty;
                            explicit_arg = Some(remainder);
                        }
                        continue;
                    }
                    self.extras.push(format!("-{explicit}"));
                    stop = start_index + 1;
                    break;
                } else if arg_count == 1 {
                    stop = start_index + 1;
                    action_tuples.push((def, vec![explicit], option_string));
                    break;
                } else {
                    return Err(ignored_explicit(
                        def.display,
                        &explicit,
                        self.key,
                        self.prefix,
                    ));
                }
            } else {
                let start = start_index + 1;
                if def.arity == 0 {
                    action_tuples.push((def, Vec::new(), option_string));
                    stop = start;
                    break;
                }
                if self.pattern.get(start) == Some(&'A') {
                    stop = start + 1;
                    action_tuples.push((def, vec![self.tokens[start].clone()], option_string));
                    break;
                }
                return Err(error_exit(
                    self.key,
                    self.prefix,
                    &format!("argument {}: expected one argument", def.display),
                ));
            }
        }
        for (def, args, _option_string) in action_tuples {
            if def.id == "help" {
                return Err(help_exit(self.key));
            }
            self.seen.insert(def.id.to_string());
            let value = args.into_iter().next();
            (self.on_option)(def.id, value)?;
        }
        Ok(stop)
    }

    fn run(mut self) -> ParseResult<Vec<String>> {
        self.scan_pattern();
        let max_option_index = self.indices.keys().copied().max();
        let mut start_index = 0usize;
        if let Some(max_option) = max_option_index {
            while start_index <= max_option {
                let mut next_option = start_index;
                while next_option <= max_option && !self.indices.contains_key(&next_option) {
                    next_option += 1;
                }
                if start_index != next_option {
                    let ended = self.consume_positionals(start_index)?;
                    if ended > start_index {
                        start_index = ended;
                        continue;
                    }
                    start_index = ended;
                }
                if !self.indices.contains_key(&start_index) {
                    let end = next_option.min(self.tokens.len());
                    if start_index < end {
                        self.extras
                            .extend(self.tokens[start_index..end].iter().cloned());
                    }
                    start_index = next_option;
                }
                start_index = self.consume_optional(start_index)?;
            }
        }
        let stop_index = self.consume_positionals(start_index)?;
        if stop_index < self.tokens.len() {
            self.extras
                .extend(self.tokens[stop_index..].iter().cloned());
        }
        let missing: Vec<&str> = self
            .required
            .iter()
            .filter(|(id, _)| !self.seen.contains(*id))
            .map(|(_, display)| *display)
            .collect();
        if !missing.is_empty() {
            return Err(error_exit(
                self.key,
                self.prefix,
                &format!(
                    "the following arguments are required: {}",
                    missing.join(", ")
                ),
            ));
        }
        Ok(self.extras)
    }
}

fn run_scanner<F, P>(
    key: &str,
    prefix: &str,
    tokens: &[String],
    options: Vec<OptDef>,
    positional: Option<PosSpec>,
    required: Vec<(&'static str, &'static str)>,
    on_option: F,
    on_positional: P,
) -> ParseResult<Vec<String>>
where
    F: FnMut(&'static str, Option<String>) -> ParseResult<()>,
    P: FnMut(Vec<String>) -> ParseResult<()>,
{
    Scanner::new(
        key,
        prefix,
        tokens,
        options,
        positional,
        required,
        on_option,
        on_positional,
    )
    .run()
}

fn scan_subcommand(
    tokens: &[String],
    key: &str,
    prefix: &str,
    choices: &[&str],
    metavar: &str,
    extras: &mut Vec<String>,
) -> ParseResult<(String, usize)> {
    let options = vec![help_opt()];
    let mut i = 0usize;
    let mut positional_only = false;
    let found;
    loop {
        if i >= tokens.len() {
            return Err(error_exit(
                key,
                prefix,
                &format!("the following arguments are required: {metavar}"),
            ));
        }
        let token = &tokens[i];
        if !positional_only {
            if token == "--" {
                positional_only = true;
                i += 1;
                continue;
            }
            if let Some(matches) = classify_optional(&options, token) {
                if matches.len() > 1 {
                    let listed = matches
                        .iter()
                        .filter_map(|entry| entry.option_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(error_exit(
                        key,
                        prefix,
                        &format!("ambiguous option: {token} could match {listed}"),
                    ));
                }
                let entry = matches.into_iter().next().unwrap();
                let Some(def) = entry.def else {
                    extras.push(token.clone());
                    i += 1;
                    continue;
                };
                if def.id == "help" {
                    if let Some(explicit) = entry.explicit {
                        let single_dash_cluster = entry
                            .option_string
                            .is_some_and(|name| !name.starts_with("--"))
                            && !explicit.is_empty();
                        if single_dash_cluster {
                            if entry.sep == Sep::Eq || explicit.starts_with('-') {
                                return Err(ignored_explicit(
                                    def.display,
                                    &explicit,
                                    key,
                                    prefix,
                                ));
                            }
                            return Err(help_exit(key));
                        }
                        return Err(ignored_explicit(def.display, &explicit, key, prefix));
                    }
                    return Err(help_exit(key));
                }
                i += 1;
                continue;
            }
            found = token.clone();
            i += 1;
            break;
        }
        found = token.clone();
        i += 1;
        break;
    }
    if !choices.contains(&found.as_str()) {
        return Err(invalid_choice(key, prefix, metavar, &found, choices));
    }
    Ok((found, i))
}

fn parse(argv: &[String]) -> ParseResult<Args> {
    let mut extras: Vec<String> = Vec::new();
    let (cmd, rest_start) =
        scan_subcommand(argv, "", "ai-council", COMMANDS, "COMMAND", &mut extras)?;
    let mut args = parse_command(&cmd, &argv[rest_start..], &mut extras)?;
    if !extras.is_empty() {
        return Err(error_exit(
            "",
            "ai-council",
            &format!("unrecognized arguments: {}", extras.join(" ")),
        ));
    }
    args.command = cmd;
    Ok(args)
}

fn parse_command(cmd: &str, tokens: &[String], extras: &mut Vec<String>) -> ParseResult<Args> {
    if cmd == "msg" {
        return parse_msg(tokens, extras);
    }
    let key: &'static str = match cmd {
        "init" => "init",
        "doctor" => "doctor",
        "run" => "run",
        "start" => "start",
        "serve" => "serve",
        "web" => "web",
        "office" => "office",
        "status" => "status",
        "decisions" => "decisions",
        "tasks" => "tasks",
        "deliver" => "deliver",
        "report" => "report",
        "agents" => "agents",
        "login" => "login",
        "quota" => "quota",
        "read" => "read",
        "find" => "find",
        "ask" => "ask",
        "documents" => "documents",
        "benchmark" => "benchmark",
        "pause" => "pause",
        "resume" => "resume",
        "stop" => "stop",
        "approve" => "approve",
        "reject" => "reject",
        "retry" => "retry",
        "cancel" => "cancel",
        _ => "init",
    };
    let prefix = format!("ai-council {cmd}");
    let mut options = vec![help_opt()];
    let mut positional: Option<PosSpec> = None;
    let mut required: Vec<(&'static str, &'static str)> = Vec::new();
    match cmd {
        "run" => {
            options.extend([
                value_opt("--repo"),
                value_opt("--project"),
                value_opt("--data"),
                flag_opt("--github", "--github/--no-github"),
                flag_opt("--no-github", "--github/--no-github"),
                flag_opt("--copilot", "--copilot/--no-copilot"),
                flag_opt("--no-copilot", "--copilot/--no-copilot"),
                value_opt("--mode"),
                value_opt("--spec"),
                value_opt("--path"),
                value_opt("--check"),
                value_opt("--tools"),
                value_opt("--reference"),
                value_opt("--document"),
                value_opt("--acceptance"),
                value_opt("--type"),
                value_opt("--risk"),
                flag_opt("--research", "--research"),
                flag_opt("--plan", "--plan/--no-plan"),
                flag_opt("--no-plan", "--plan/--no-plan"),
                value_opt("--tasks"),
                value_opt("--deadline"),
                flag_opt("--submit-only", "--submit-only"),
            ]);
            positional = Some(PosSpec {
                id: "objective",
                display: "objective",
                kind: PosKind::Optional,
            });
            required.push(("--repo", "--repo"));
        }
        "start" => {
            options.extend([
                value_opt("--repo"),
                value_opt("--mode"),
                value_opt("--reference"),
                value_opt("--document"),
                value_opt("--tools"),
                value_opt("--deadline"),
                flag_opt("--ask-again", "--ask-again"),
                flag_opt("--submit-only", "--submit-only"),
            ]);
            positional = Some(PosSpec {
                id: "wish",
                display: "wish",
                kind: PosKind::Star,
            });
        }
        "web" => options.push(flag_opt("--open", "--open")),
        "tasks" => {
            options.push(flag_opt("--all", "--all"));
            positional = Some(PosSpec {
                id: "id",
                display: "id",
                kind: PosKind::Optional,
            });
        }
        "status" | "decisions" => {
            positional = Some(PosSpec {
                id: "job",
                display: "job",
                kind: PosKind::Optional,
            });
        }
        "deliver" => {
            options.extend([
                value_opt("--branch"),
                flag_opt("--push", "--push"),
            ]);
            positional = Some(PosSpec {
                id: "id",
                display: "id",
                kind: PosKind::One,
            });
            required.push(("id", "id"));
        }
        "report" => options.push(value_opt("--since")),
        "quota" => options.push(flag_opt("--refresh", "--refresh")),
        "login" => {
            positional = Some(PosSpec {
                id: "program",
                display: "program",
                kind: PosKind::One,
            });
            required.push(("program", "program"));
        }
        "read" => {
            positional = Some(PosSpec {
                id: "files",
                display: "FILE",
                kind: PosKind::Plus,
            });
            required.push(("files", "FILE"));
        }
        "find" => {
            options.push(value_opt("--limit"));
            positional = Some(PosSpec {
                id: "words",
                display: "words",
                kind: PosKind::Plus,
            });
            required.push(("words", "words"));
        }
        "ask" => {
            options.push(value_opt("--document"));
            positional = Some(PosSpec {
                id: "question",
                display: "question",
                kind: PosKind::Plus,
            });
            required.push(("question", "question"));
        }
        "documents" => {
            options.extend([
                value_opt("--page"),
                flag_opt("--remove", "--remove"),
            ]);
            positional = Some(PosSpec {
                id: "id",
                display: "id",
                kind: PosKind::Optional,
            });
        }
        "benchmark" => {
            options.extend([
                value_opt("--setup"),
                value_opt("--task"),
                value_opt("--repeat"),
                value_opt("--at-once"),
                flag_opt("--report", "--report"),
            ]);
        }
        "pause" | "resume" => {
            positional = Some(PosSpec {
                id: "provider",
                display: "provider",
                kind: PosKind::Optional,
            });
        }
        "approve" | "reject" | "retry" | "cancel" => {
            positional = Some(PosSpec {
                id: "id",
                display: "id",
                kind: PosKind::One,
            });
            required.push(("id", "id"));
        }
        _ => {}
    }
    let mut args = Args::defaults(cmd);
    let command_for_apply = cmd;
    let key_ref = key;
    let prefix_ref = prefix.as_str();
    let extras_out = run_scanner(
        key_ref,
        prefix_ref,
        tokens,
        options,
        positional,
        required,
        |id, value| {
            let found = value.unwrap_or_default();
            match (command_for_apply, id) {
                ("run", "--repo") => args.repo = Some(PathBuf::from(found)),
                ("run", "--project") => args.project = Some(found),
                ("run", "--data") => {
                    if !DATA_CHOICES.contains(&found.as_str()) {
                        return Err(invalid_choice(
                            key_ref,
                            prefix_ref,
                            "--data",
                            &found,
                            DATA_CHOICES,
                        ));
                    }
                    args.data = found;
                }
                ("run", "--github") => args.github = Some(true),
                ("run", "--no-github") => args.github = Some(false),
                ("run", "--copilot") => args.copilot = Some(true),
                ("run", "--no-copilot") => args.copilot = Some(false),
                ("run", "--mode") => args.mode = Some(found),
                ("run", "--spec") => args.spec = Some(PathBuf::from(found)),
                ("run", "--path") => args.path.push(found),
                ("run", "--check") => args.check.push(found),
                ("run", "--tools") => args.tools.push(PathBuf::from(found)),
                ("run", "--reference") => args.reference.push(PathBuf::from(found)),
                ("run", "--document") => args.document.push(found),
                ("run", "--acceptance") => args.acceptance.push(found),
                ("run", "--type") => {
                    if !TYPE_CHOICES.contains(&found.as_str()) {
                        return Err(invalid_choice(
                            key_ref,
                            prefix_ref,
                            "--type",
                            &found,
                            TYPE_CHOICES,
                        ));
                    }
                    args.r#type = Some(found);
                }
                ("run", "--risk") => {
                    if !RISK_CHOICES.contains(&found.as_str()) {
                        return Err(invalid_choice(
                            key_ref,
                            prefix_ref,
                            "--risk",
                            &found,
                            RISK_CHOICES,
                        ));
                    }
                    args.risk = found;
                }
                ("run", "--research") => args.research = true,
                ("run", "--plan") => args.plan = Some(true),
                ("run", "--no-plan") => args.plan = Some(false),
                ("run", "--tasks") => args.tasks = Some(PathBuf::from(found)),
                ("run", "--deadline") => args.deadline = Some(found),
                ("run", "--submit-only") => args.submit_only = true,

                ("start", "--repo") => args.repo = Some(PathBuf::from(found)),
                ("start", "--mode") => args.mode = Some(found),
                ("start", "--reference") => args.reference.push(PathBuf::from(found)),
                ("start", "--document") => args.document.push(found),
                ("start", "--tools") => args.tools.push(PathBuf::from(found)),
                ("start", "--deadline") => args.deadline = Some(found),
                ("start", "--ask-again") => args.ask_again = true,
                ("start", "--submit-only") => args.submit_only = true,

                ("web", "--open") => args.open = true,
                ("tasks", "--all") => args.all = true,
                ("deliver", "--branch") => args.branch = Some(found),
                ("deliver", "--push") => args.push = true,
                ("report", "--since") => args.since = found,
                ("quota", "--refresh") => args.refresh = true,

                ("find", "--limit") => {
                    args.limit = parse_int(&found, "--limit", key_ref, prefix_ref)?;
                }
                ("ask", "--document") => args.document.push(found),
                ("documents", "--page") => {
                    args.page = Some(parse_int(&found, "--page", key_ref, prefix_ref)?);
                }
                ("documents", "--remove") => args.remove = true,

                ("benchmark", "--setup") => {
                    let setups: Vec<&str> = SETUPS.keys().map(String::as_str).collect();
                    if !setups.contains(&found.as_str()) {
                        return Err(invalid_choice(
                            key_ref,
                            prefix_ref,
                            "--setup",
                            &found,
                            &setups,
                        ));
                    }
                    args.setup.push(found);
                }
                ("benchmark", "--task") => args.bench_tasks.push(found),
                ("benchmark", "--repeat") => {
                    args.repeat = parse_int(&found, "--repeat", key_ref, prefix_ref)?;
                }
                ("benchmark", "--at-once") => {
                    args.at_once = parse_int(&found, "--at-once", key_ref, prefix_ref)?;
                }
                ("benchmark", "--report") => args.report = true,
                _ => {}
            }
            Ok(())
        },
        |values| {
            match command_for_apply {
                "run" => args.objective = values.into_iter().next(),
                "start" => args.wish = values,
                "status" | "decisions" => args.job = values.into_iter().next(),
                "tasks" | "documents" => args.id = values.into_iter().next(),
                "read" => {
                    args.files = values.into_iter().map(PathBuf::from).collect();
                }
                "find" => args.words = values,
                "ask" => args.question = values,
                "login" => {
                    let program = values.into_iter().next().unwrap_or_default();
                    if !LOGIN_CHOICES.contains(&program.as_str()) {
                        return Err(invalid_choice(
                            key_ref,
                            prefix_ref,
                            "program",
                            &program,
                            LOGIN_CHOICES,
                        ));
                    }
                    args.program = program;
                }
                "deliver" | "approve" | "reject" | "retry" | "cancel" => {
                    args.id = values.into_iter().next();
                }
                "pause" | "resume" => args.provider = values.into_iter().next(),
                _ => {}
            }
            Ok(())
        },
    )?;
    extras.extend(extras_out);
    Ok(args)
}

fn parse_msg(tokens: &[String], extras: &mut Vec<String>) -> ParseResult<Args> {
    let (action, rest_start) = scan_subcommand(
        tokens,
        "msg",
        "ai-council msg",
        MSG_ACTIONS,
        "ACTION",
        extras,
    )?;
    let key: &'static str = if action == "read" {
        "msg read"
    } else {
        "msg send"
    };
    let prefix = format!("ai-council msg {action}");
    let prefix_ref = prefix.as_str();
    let mut args = Args::defaults(key);
    args.action = action.clone();
    let options = if action == "read" {
        vec![help_opt(), value_opt("--limit")]
    } else {
        vec![
            help_opt(),
            value_opt("--to"),
            value_opt("--task"),
            value_opt("--reply-to"),
            value_opt("--type"),
        ]
    };
    let positional = if action == "read" {
        Some(PosSpec {
            id: "job",
            display: "job",
            kind: PosKind::Optional,
        })
    } else {
        Some(PosSpec {
            id: "body",
            display: "body",
            kind: PosKind::One,
        })
    };
    let required: Vec<(&'static str, &'static str)> = if action == "read" {
        Vec::new()
    } else {
        vec![("--to", "--to"), ("--task", "--task"), ("body", "body")]
    };
    let action_for_apply = action.as_str();
    let extras_out = run_scanner(
        key,
        prefix_ref,
        &tokens[rest_start..],
        options,
        positional,
        required,
        |id, value| {
            let found = value.unwrap_or_default();
            match (action_for_apply, id) {
                ("read", "--limit") => {
                    args.limit = parse_int(&found, "--limit", key, prefix_ref)?;
                }
                ("send", "--to") => args.to = Some(found),
                ("send", "--task") => args.task = Some(found),
                ("send", "--reply-to") => args.reply_to = Some(found),
                ("send", "--type") => {
                    if !MESSAGE_CHOICES.contains(&found.as_str()) {
                        return Err(invalid_choice(
                            key,
                            prefix_ref,
                            "--type",
                            &found,
                            MESSAGE_CHOICES,
                        ));
                    }
                    args.message_type = found;
                }
                _ => {}
            }
            Ok(())
        },
        |values| {
            if action_for_apply == "read" {
                args.job = values.into_iter().next();
            } else {
                args.body = values.into_iter().next().unwrap_or_default();
            }
            Ok(())
        },
    )?;
    extras.extend(extras_out);
    Ok(args)
}

pub fn seconds(text: &str) -> Result<f64, UsageError> {
    let error = || {
        UsageError(format!(
            "not a time span: {}; use for example 90m, 8h or 2d",
            repr(text)
        ))
    };
    let trimmed = text.trim();
    let Some(unit) = trimmed.chars().next_back() else {
        return Err(error());
    };
    let multiplier = match unit {
        'm' => 60.0,
        'h' => 3600.0,
        'd' => 86400.0,
        _ => return Err(error()),
    };
    let number: String = trimmed[..trimmed.len() - unit.len_utf8()].to_string();
    let mut parts = number.split('.');
    let whole = parts.next().unwrap_or("");
    let fraction = parts.next();
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.chars().all(|ch| ch.is_ascii_digit())
        || fraction.is_some_and(|part| part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()))
    {
        return Err(error());
    }
    let value = number.parse::<f64>().map_err(|_| error())?;
    Ok(value * multiplier)
}

fn toml_to_json(value: toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Integer(number) => Value::Number(number.into()),
        toml::Value::Float(number) => json!(number),
        toml::Value::Boolean(value) => Value::Bool(value),
        toml::Value::Datetime(value) => Value::String(value.to_string()),
        toml::Value::Array(items) => Value::Array(items.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(table) => {
            let mut map = Map::new();
            for (name, value) in table {
                map.insert(name, toml_to_json(value));
            }
            Value::Object(map)
        }
    }
}

pub fn graph(args: &Args, plan: bool) -> Result<TaskGraph, CliError> {
    if let Some(tasks_path) = &args.tasks {
        if args.objective.is_some()
            || args.spec.is_some()
            || !args.path.is_empty()
            || !args.check.is_empty()
            || !args.acceptance.is_empty()
            || args.plan.is_some()
            || args.r#type.is_some()
        {
            return Err(UsageError(
                "with --tasks everything about the tasks belongs into that file".to_string(),
            )
            .into());
        }
        let text = fs::read_to_string(tasks_path)?;
        let value: toml::Value =
            toml::from_str(&text).map_err(|error| CliError::Other(error.to_string()))?;
        let graph = models::parse::<TaskGraph>(toml_to_json(value))?;
        return Ok(graph);
    }
    let Some(objective) = args.objective.clone() else {
        return Err(UsageError("say what to do, or use --tasks".to_string()).into());
    };
    if objective.is_empty() {
        return Err(UsageError("say what to do, or use --tasks".to_string()).into());
    }
    if args.plan == Some(true) && args.research {
        return Err(UsageError(
            "--plan makes tasks that change something; --research changes nothing".to_string(),
        )
        .into());
    }
    let mut kind = "implement";
    let mut role = "junior_developer";
    if args.research {
        kind = "research";
        role = "junior_explorer";
    } else if args.plan.unwrap_or(plan) {
        kind = "plan";
        role = "chief_architect";
    }
    let specification = match &args.spec {
        Some(path) => fs::read_to_string(path)?,
        None => String::new(),
    };
    let permitted_paths: Vec<String> = if args.path.is_empty() {
        vec!["**".to_string()]
    } else {
        args.path.clone()
    };
    let validation: Vec<Value> = args
        .check
        .iter()
        .map(|run| json!({"run": run}))
        .collect();
    let mut contract = Map::new();
    contract.insert("objective".to_string(), Value::String(objective));
    contract.insert(
        "specification".to_string(),
        Value::String(specification),
    );
    contract.insert("kind".to_string(), Value::String(kind.to_string()));
    contract.insert("role".to_string(), Value::String(role.to_string()));
    contract.insert(
        "permitted_paths".to_string(),
        json!(permitted_paths),
    );
    contract.insert("acceptance_paths".to_string(), json!(args.acceptance));
    contract.insert("validation".to_string(), Value::Array(validation));
    contract.insert("risk".to_string(), Value::String(args.risk.clone()));
    contract.insert(
        "change".to_string(),
        match &args.r#type {
            Some(change) => Value::String(change.clone()),
            None => Value::Null,
        },
    );
    let value = json!({
        "tasks": [{
            "key": "main",
            "depends_on": [],
            "priority": 0,
            "contract": Value::Object(contract),
        }]
    });
    Ok(models::parse::<TaskGraph>(value)?)
}

fn github_usage(settings: &Settings, args: &Args) -> Result<(bool, bool), CliError> {
    let policy: DataPolicy = args.data.parse().map_err(CliError::Other)?;
    let allowed = policy == DataPolicy::ExternalAllowed;
    if args.github == Some(true) && !allowed {
        return Err(UsageError(
            "--github sends the code to GitHub, so it needs --data external_allowed".to_string(),
        )
        .into());
    }
    let github = match args.github {
        None => allowed && settings.github.enabled,
        Some(value) => value,
    };
    if args.copilot == Some(true) && !github {
        return Err(
            UsageError("--copilot reviews pull requests, so it needs --github".to_string()).into(),
        );
    }
    let copilot = github && args.copilot.unwrap_or(settings.github.copilot);
    Ok((github, copilot))
}

async fn origin_for(source: &Path) -> Result<remote::Origin, CliError> {
    let origin = remote::origin(source).await?;
    match GitHub::default().may_push(&origin.repository).await {
        Ok(true) => Ok(origin),
        Ok(false) => Err(SourceError(format!(
            "your login of `gh` may not push to {}",
            origin.repository
        ))
        .into()),
        Err(error) => Err(SourceError(format!("GitHub: {error}")).into()),
    }
}

async fn check_base(origin: &remote::Origin, commit: &str) -> Result<(), CliError> {
    match GitHub::default()
        .contains(&origin.repository, &origin.base, commit)
        .await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(SourceError(format!(
            "the last commit here is not in {} on GitHub yet; push it first",
            origin.base
        ))
        .into()),
        Err(error) => Err(SourceError(format!("GitHub: {error}")).into()),
    }
}

/// What is known about a job before anybody says what to do in it.
#[derive(Clone, Debug)]
pub struct Frame {
    pub source: PathBuf,
    pub mode: String,
    pub github: bool,
    pub copilot: bool,
    pub tools: Vec<String>,
    pub near: Vec<PathBuf>,
    pub lasts: Option<f64>,
    pub origin: Option<remote::Origin>,
}

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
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

fn resolve_path(path: &Path) -> PathBuf {
    let expanded = expanduser(path);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&expanded))
            .unwrap_or(expanded)
    };
    if let Ok(found) = fs::canonicalize(&absolute) {
        return found;
    }
    // `Path.resolve()` also resolves the longest existing prefix. Canonicalizing the parent chain
    // covers the usual case of a path below an existing folder.
    let mut tail = Vec::new();
    let mut probe = absolute.as_path();
    let mut base: Option<PathBuf> = None;
    loop {
        if let Ok(found) = fs::canonicalize(probe) {
            base = Some(found);
            break;
        }
        match (probe.parent(), probe.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                probe = parent;
            }
            _ => break,
        }
    }
    if let Some(mut resolved) = base {
        for part in tail.into_iter().rev() {
            resolved.push(part);
        }
        return resolved;
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

pub async fn frame(settings: &Settings, args: &Args) -> Result<Frame, CliError> {
    let (github, copilot) = github_usage(settings, args)?;
    let mode = args.mode.clone().unwrap_or_else(|| settings.mode.clone());
    if !settings.modes.contains_key(&mode) {
        let names = settings
            .modes
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(UsageError(format!("--mode {mode}: there are only {names}")).into());
    }
    if !args.document.is_empty() && !settings.fhnw_allowed {
        return Err(UsageError(
            "--document needs fhnw_allowed in the configuration, because agents at Planet Express read it"
                .to_string(),
        )
        .into());
    }
    let source = resolve_path(args.repo.as_deref().unwrap_or(Path::new(".")));
    let mut tools: Vec<String> = Vec::new();
    for folder in &args.tools {
        tools.push(check_tools(folder, None)?.display().to_string());
    }
    for folder in toolchains(&source, None) {
        tools.push(folder.display().to_string());
    }
    let mut near: Vec<PathBuf> = Vec::new();
    for folder in &args.reference {
        let checked = check_reference(folder, &settings.state())?;
        if !near.contains(&checked) {
            near.push(checked);
        }
    }
    let lasts = match &args.deadline {
        Some(text) if !text.is_empty() => Some(seconds(text)?),
        _ => None,
    };
    let origin = if github && !args.research {
        Some(origin_for(&source).await?)
    } else {
        None
    };
    Ok(Frame {
        source,
        mode,
        github,
        copilot,
        tools,
        near,
        lasts,
        origin,
    })
}

pub async fn submit(
    settings: &Settings,
    db: &Rc<Database>,
    args: &Args,
    known: Option<Frame>,
    contract: Option<Value>,
    deliver: bool,
) -> Result<String, CliError> {
    let known = match known {
        Some(known) => known,
        None => frame(settings, args).await?,
    };
    let plan = settings
        .modes
        .get(&known.mode)
        .map(|mode| mode.plan)
        .unwrap_or(false);
    let mut tasks = graph(args, plan)?;
    if let Some(extra) = contract.filter(|extra| !extra.is_null()) {
        let mut value = serde_json::to_value(&tasks)?;
        if let Some(first) = value
            .get_mut("tasks")
            .and_then(|tasks| tasks.get_mut(0))
            .and_then(|task| task.get_mut("contract"))
            .and_then(Value::as_object_mut)
        {
            if let Some(fields) = extra.as_object() {
                for (name, field) in fields {
                    first.insert(name.clone(), field.clone());
                }
            }
        }
        tasks = models::parse::<TaskGraph>(value)?;
    }
    let project = args
        .project
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            known
                .source
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    let objective = args
        .objective
        .clone()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| {
            let name = args
                .tasks
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("{} tasks from {name}", tasks.tasks.len())
        });
    let data_policy: DataPolicy = args.data.parse().map_err(CliError::Other)?;
    let mut job = job_from(
        &project,
        &objective,
        &known.source.to_string_lossy(),
        data_policy,
        settings.fhnw_allowed,
        known.github,
        known.copilot,
        &known.mode,
    );
    job.tools = known.tools.clone();
    if let Some(lasts) = known.lasts {
        if lasts != 0.0 {
            job.deadline = Some(now() + lasts);
        }
    }
    let job_id = job.id.clone();
    let workspaces = Workspaces::new(settings.worktrees());
    let store = TaskStore::new(Rc::clone(db));
    let outcome: Result<(), CliError> = async {
        if !args.document.is_empty() {
            documents::share_with(settings, &job_id, &args.document)?;
        }
        job.base_commit = workspaces.create(&job_id, &known.source).await?;
        if let Some(origin) = &known.origin {
            check_base(origin, &job.base_commit).await?;
        }
        let into = place(&settings.worktrees(), &job_id);
        for taken in take(&known.near, &into, &settings.state()).await? {
            print_line(&taken.to_string());
        }
        let origin = known.origin.clone();
        let job_for_tx = job.clone();
        db.tx(|| -> Result<(), CliError> {
            store.create_job(job_for_tx)?;
            store.submit(&job_id, &tasks)?;
            if let Some(origin) = &origin {
                Pulls::new(Rc::clone(db)).add(&job_id, origin)?;
            }
            if deliver {
                delivery::agree(db, &job_id)?;
            }
            Ok(())
        })?;
        Ok(())
    }
    .await;
    if let Err(error) = outcome {
        workspaces.discard(&job_id);
        let _ = fs::remove_dir_all(settings.documents(&job_id));
        return Err(error);
    }
    Ok(job_id)
}

/// Runs the office in this process until it is idle or stopped by Ctrl-C or SIGTERM.
pub async fn work(settings: &Settings, until_idle: bool) -> Result<(), CliError> {
    let db = Rc::new(Database::open(&settings.database())?);
    let office = Orchestrator::new(
        Rc::new(settings.clone()),
        db,
        |office| default_adapters(office),
    );
    let interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
    let terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
    let mut handles = Vec::new();
    if let Ok(mut stream) = interrupt {
        let office = Rc::clone(&office);
        handles.push(tokio::task::spawn_local(async move {
            if stream.recv().await.is_some() {
                office.stop();
            }
        }));
    }
    if let Ok(mut stream) = terminate {
        let office = Rc::clone(&office);
        handles.push(tokio::task::spawn_local(async move {
            if stream.recv().await.is_some() {
                office.stop();
            }
        }));
    }
    let outcome = office.run(until_idle).await;
    for handle in handles {
        handle.abort();
    }
    outcome?;
    Ok(())
}

/// `_login` in the reference.
pub fn login(settings: &Settings, name: &str) -> Result<i32, CliError> {
    let program = supported(name).expect("program was checked by the parser");
    let folder = tempfile::tempdir()?;
    let (command, env) = sign_in(settings, &program, folder.path())?;
    let code = Command::new(&command[0])
        .args(&command[1..])
        .current_dir(folder.path())
        .env_clear()
        .envs(env.iter().map(|(key, value)| (key.clone(), value.clone())))
        .status()?
        .code()
        .unwrap_or(-1);
    if code == 0 && !program.logged_in(&settings.login(name)) {
        print_line(&format!(
            "{name} says that it is logged in, but {} is not there.",
            settings.login(name).join(&program.login).display()
        ));
        return Ok(1);
    }
    if code == 0 {
        print_line(&format!(
            "The office has its own login now, in {}. Yours is unchanged.",
            settings.login(name).display()
        ));
    }
    Ok(code)
}

async fn refresh(settings: &Settings, db: &Rc<Database>) -> Result<(), CliError> {
    for (name, provider) in settings.providers.iter() {
        if !provider.enabled {
            continue;
        }
        let outcome: Result<(), Unreadable> = match provider.kind.as_str() {
            "claude" => allowances::check_claude(settings).await,
            "codex" => match allowances::ask_codex(settings).await {
                Ok((found, _)) => {
                    Allowances::new(Rc::clone(db)).save(name, &found, true)?;
                    Ok(())
                }
                Err(error) => Err(error),
            },
            "antigravity" => match allowances::ask_antigravity(settings).await {
                Ok(found) => {
                    Allowances::new(Rc::clone(db)).save(name, &found, true)?;
                    Ok(())
                }
                Err(error) => Err(error),
            },
            _ => Ok(()),
        };
        if let Err(error) = outcome {
            print_line(&format!("{name}: {error}"));
        }
    }
    Ok(())
}

async fn start(settings: &Settings, db: &Rc<Database>, args: &Args) -> Result<i32, CliError> {
    if let Some(reason) = blocked(db)? {
        print_line(&reason);
        return Ok(1);
    }
    let source = resolve_path(args.repo.as_deref().unwrap_or(Path::new(".")));
    if !source.join(".git").exists() {
        return Err(UsageError(format!(
            "{} is not a git repository. Go into the folder of your project or use --repo; for a new project, make a folder, `git init` it and commit a README",
            source.display()
        ))
        .into());
    }
    let known_docs = documents::known(settings)?;
    let wanted_docs: HashSet<String> = args.document.iter().cloned().collect();
    if !wanted_docs.is_subset(&known_docs) {
        let mut missing: Vec<String> = wanted_docs.difference(&known_docs).cloned().collect();
        missing.sort();
        return Err(UsageError(format!(
            "no such document in the library: {}",
            missing.join(", ")
        ))
        .into());
    }
    let mut person = Terminal::interactive();
    let chosen = choices(db.as_ref(), &source, &mut person, args.ask_again)?;
    let mut wanted: Vec<String> = vec![
        format!("--repo={}", source.display()),
        format!("--data={}", chosen.data),
    ];
    for document in &args.document {
        wanted.push(format!("--document={document}"));
    }
    wanted.push(if chosen.result == ChoiceResult::Github {
        "--github".to_string()
    } else {
        "--no-github".to_string()
    });
    if chosen.copilot {
        wanted.push("--copilot".to_string());
    }
    let tools: Vec<PathBuf> = if args.tools.is_empty() {
        environment(&source)
    } else {
        args.tools.clone()
    };
    for folder in tools {
        wanted.push(format!("--tools={}", folder.display()));
    }
    if args.submit_only {
        wanted.push("--submit-only".to_string());
    }
    for folder in &args.reference {
        wanted.push(format!("--reference={}", folder.display()));
    }
    if let Some(mode) = &args.mode {
        wanted.push(format!("--mode={mode}"));
    }
    if let Some(deadline) = &args.deadline {
        wanted.push(format!("--deadline={deadline}"));
    }
    let mut frame_argv = wanted.clone();
    frame_argv.push("--".to_string());
    frame_argv.push("x".to_string());
    let mut extras = Vec::new();
    let parsed_frame = parse_command("run", &frame_argv, &mut extras).map_err(|exit| {
        CliError::Usage(UsageError(exit.stderr.unwrap_or_default().trim().to_string()))
    })?;
    if !extras.is_empty() {
        return Err(CliError::Other(format!(
            "unrecognized arguments: {}",
            extras.join(" ")
        )));
    }
    let known = frame(settings, &parsed_frame).await?;
    let (commit, project) = look(settings, &source, &known.tools, &known.near).await?;
    if let Some(origin) = &known.origin {
        check_base(origin, &commit).await?;
    }
    let mut wish = args.wish.join(" ");
    while wish.is_empty() {
        wish = person.ask("What shall be done?", "");
    }
    let outline = match talk(settings, db, &project, &mut person, &wish).await {
        Ok(found) => found,
        Err(start_cli::StartError::Outline(error)) => {
            return Err(UsageError(format!(
                "{error}. You can start without the talk: `ai-council run`"
            ))
            .into());
        }
        Err(start_cli::StartError::Direct(error)) => {
            return Err(UsageError(format!(
                "{error}. You can start without the talk: `ai-council run`"
            ))
            .into());
        }
        Err(other) => return Err(other.into()),
    };
    let Some(outline) = outline else {
        print_line("Nothing was started.");
        return Ok(1);
    };
    let mut run_argv = wanted;
    run_argv.push("--".to_string());
    run_argv.push(outline.objective.clone());
    let mut extras = Vec::new();
    let run = parse_command("run", &run_argv, &mut extras).map_err(|exit| {
        CliError::Usage(UsageError(exit.stderr.unwrap_or_default().trim().to_string()))
    })?;
    if !extras.is_empty() {
        return Err(CliError::Other(format!(
            "unrecognized arguments: {}",
            extras.join(" ")
        )));
    }
    run_job(
        settings,
        db,
        &run,
        Some(known),
        Some(contract_fields(&outline)),
        chosen.result == ChoiceResult::Branch,
    )
    .await
}

async fn run_job(
    settings: &Settings,
    db: &Rc<Database>,
    args: &Args,
    known: Option<Frame>,
    contract: Option<Value>,
    deliver: bool,
) -> Result<i32, CliError> {
    let job = submit(settings, db, args, known, contract, deliver).await?;
    print_line(&format!("Submitted job {job}."));
    if wake(settings) {
        print_line("The office is already open and takes it from here. Follow it with `ai-council status`.");
        return Ok(0);
    }
    if args.submit_only {
        print_line("Start the office with `ai-council serve`.");
        return Ok(0);
    }
    if let Some(reason) = blocked(db)? {
        print_line(&reason);
        return Ok(1);
    }
    let _page = show_page(settings)?;
    print_line("Working. Ctrl-C pauses the work; `ai-council serve` continues it.");
    work(settings, true).await?;
    print_line(&views::status(db, settings, Some(&job))?);
    let finished = TaskStore::new(Rc::clone(db)).job(&job)?.state == JobState::Finished;
    if let Some(pull) = Pulls::new(Rc::clone(db)).get(&job)? {
        print_line(&views::pull_text(&pull));
    } else if finished {
        let done = delivery::outcome(db, &job)?;
        if !done.is_empty() {
            print_line(&done);
        } else if !args.research {
            print_line(&format!("Take the result with `ai-council deliver {job}`."));
        }
    }
    Ok(if finished { 0 } else { 2 })
}

async fn benchmark(
    settings: &Settings,
    db: &Rc<Database>,
    args: &Args,
) -> Result<i32, CliError> {
    let file = settings.artifacts().join("benchmark").join("results.jsonl");
    let mut setups = Vec::new();
    if args.setup.is_empty() {
        for setup in SETUPS.values() {
            if !setup.premium() {
                setups.push(setup.clone());
            }
        }
    } else {
        let mut seen = HashSet::new();
        for name in &args.setup {
            if seen.insert(name.clone()) {
                if let Some(setup) = SETUPS.get(name) {
                    setups.push(setup.clone());
                }
            }
        }
    }
    if !args.report {
        if let Some(reason) = blocked(db)? {
            return Err(UsageError(reason).into());
        }
        if is_open(settings) {
            return Err(UsageError(
                "the office is open, and both would disturb each other; close it first".to_string(),
            )
            .into());
        }
        let switched_on: HashSet<Reach> = settings
            .providers
            .values()
            .filter(|provider| provider.enabled)
            .map(|provider| provider.reach)
            .collect();
        if setups.iter().any(|setup| setup.premium()) && !switched_on.contains(&Reach::External) {
            return Err(UsageError(
                "this needs a premium provider; switch one on in config/local.toml".to_string(),
            )
            .into());
        }
        let names: Vec<&str> = args.bench_tasks.iter().map(String::as_str).collect();
        let tasks: Vec<BenchTask> = bench_tasks::load(
            &settings.root.join("benchmark").join("tasks"),
            if names.is_empty() { None } else { Some(&names) },
        )?;
        let say: crate::benchmark::runner::Say = Rc::new(|text: &str| {
            print_line(text);
        });
        let runner = Benchmark::new(
            settings,
            &setups,
            &file,
            say,
            BenchmarkOptions::default(),
        );
        let outcome = runner
            .run(tasks.iter(), args.repeat, args.at_once as usize)
            .await;
        if let Err(error) = outcome {
            match error {
                RunnerError::Interrupted(interrupted) => {
                    print_line(&format!(
                        "Interrupted: {interrupted}. The same command goes on with what is missing."
                    ));
                    return Ok(1);
                }
                other => return Err(other.into()),
            }
        }
    }
    let results = read_results(&file).map_err(CliError::Other)?;
    let names: Vec<&str> = SETUPS.keys().map(String::as_str).collect();
    write_stdout(&compare(results, &names));
    Ok(0)
}

fn show_page(settings: &Settings) -> Result<Option<Page>, CliError> {
    let page = match Page::new(Rc::new(settings.clone()), None) {
        Ok(page) => page,
        Err(_) => {
            print_line("The web page is already open elsewhere, or its port is in use; `ai-council web` tells which.");
            return Ok(None);
        }
    };
    page.start()?;
    print_line(&format!("Web page: {}", page.url()));
    Ok(Some(page))
}

async fn answers(settings: &Settings) -> Result<bool, CliError> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|error| CliError::Other(error.to_string()))?;
    let url = format!("http://127.0.0.1:{}/", settings.web.port);
    let found = match client.get(url).send().await {
        Ok(response) => response,
        Err(_) => return Ok(false),
    };
    let server = found
        .headers()
        .get("server")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    if server != NAME {
        return Err(UsageError(format!(
            "port {} is used by another program; set another one in config/local.toml",
            settings.web.port
        ))
        .into());
    }
    Ok(true)
}

async fn web(settings: &Settings, open_: bool) -> Result<i32, CliError> {
    let mut url = address(&access_key(settings)?, settings.web.port);
    let mut page: Option<Page> = None;
    if !answers(settings).await? {
        let opened = Page::new(Rc::new(settings.clone()), None)?;
        opened.start()?;
        url = opened.url();
        page = Some(opened);
    }
    print_line(&format!("Web page: {url}"));
    if open_ {
        let _ = webbrowser::open(&url);
    }
    if page.is_none() {
        print_line("It is already shown by another `ai-council` command and closes together with it.");
        return Ok(0);
    }
    print_line("Ctrl-C closes the page. The office itself is not affected.");
    let _ = tokio::signal::ctrl_c().await;
    Ok(0)
}

fn blocked(db: &Database) -> Result<Option<String>, CliError> {
    if db.flag(KILL)?.is_some_and(|value| !value.is_empty()) {
        return Ok(Some(
            "The office was stopped. Allow work again with `ai-council resume`.".to_string(),
        ));
    }
    if db.flag(PAUSED)?.is_some_and(|value| !value.is_empty()) {
        return Ok(Some(
            "The office is paused. Allow work again with `ai-council resume`.".to_string(),
        ));
    }
    Ok(None)
}

pub async fn dispatch(settings: Settings, args: Args) -> Result<i32, CliError> {
    let settings = Rc::new(settings);
    let database_path = settings.database();
    if let Some(parent) = database_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(settings.worktrees())?;
    fs::create_dir_all(settings.artifacts())?;
    let db = Rc::new(Database::open(&database_path)?);
    let control = Control::new(Rc::clone(&settings), Rc::clone(&db));
    let outcome: Result<i32, CliError> = match args.command.as_str() {
        "init" => {
            print_line(&format!(
                "Ready: {}\nNext: `ai-council doctor`",
                settings.root.display()
            ));
            Ok(0)
        }
        "doctor" => {
            let found = examine(&settings, &db).await?;
            for check in &found {
                print_line(&format!(
                    "{} {}: {}",
                    if check.ok { "ok     " } else { "PROBLEM" },
                    check.name,
                    check.detail
                ));
            }
            Ok(if found.iter().all(|check| check.ok) { 0 } else { 1 })
        }
        "start" => start(&settings, &db, &args).await,
        "run" => run_job(&settings, &db, &args, None, None, false).await,
        "serve" => {
            if let Some(reason) = blocked(&db)? {
                print_line(&reason);
            }
            let _page = show_page(&settings)?;
            print_line("The office is open. Ctrl-C closes it; open work continues next time.");
            work(&settings, false).await?;
            Ok(0)
        }
        "web" => web(&settings, args.open).await,
        "office" => {
            let options = office::WatchOptions {
                terminal: io::stdout().is_terminal(),
                ..Default::default()
            };
            let mut out = OutWriter;
            match office::watch(&db, &settings, &mut out, &options) {
                Ok(()) => Ok(0),
                Err(office::WatchError::Interrupted) => Ok(0),
                Err(office::WatchError::Io(error))
                    if error.kind() == io::ErrorKind::BrokenPipe =>
                {
                    Ok(0)
                }
                Err(error) => Err(error.into()),
            }
        }
        "status" => {
            print_line(&views::status(&db, &settings, args.job.as_deref())?);
            Ok(0)
        }
        "tasks" => {
            if let Some(id) = args.id.as_deref().filter(|id| id.starts_with("t-")) {
                print_line(&views::task(&db, &settings, id)?);
            } else {
                print_line(&views::tasks(
                    &db,
                    &settings,
                    args.id.as_deref(),
                    Some(args.all),
                )?);
            }
            Ok(0)
        }
        "report" => {
            let at = now();
            let since = seconds(&args.since)?;
            let report = report::collect(&db, &settings, at - since, at)?;
            write_stdout(&report::markdown(&report));
            Ok(0)
        }
        "agents" => {
            print_line(&views::agents(&db, &settings)?);
            Ok(0)
        }
        "login" => login(&settings, &args.program),
        "quota" => {
            if args.refresh {
                refresh(&settings, &db).await?;
            }
            print_line(&views::quota(&db, &settings)?);
            Ok(0)
        }
        "decisions" => {
            print_line(&views::decisions(&db, &settings, args.job.as_deref())?);
            Ok(0)
        }
        "msg" if args.action == "read" => {
            print_line(&views::messages(
                &db,
                &settings,
                args.job.as_deref(),
                Some(args.limit),
            )?);
            Ok(0)
        }
        "msg" => {
            let message_type: MessageType = args.message_type.parse().map_err(CliError::Other)?;
            let sent = control.send(
                args.task.as_deref().unwrap_or(""),
                args.to.as_deref().unwrap_or(""),
                &args.body,
                Some(message_type),
                args.reply_to.as_deref(),
            )?;
            print_line(&format!("Sent {} to {}.", sent.id, sent.recipient));
            Ok(0)
        }
        "read" => {
            if let Some(reason) = blocked(&db)? {
                print_line(&reason);
                Ok(1)
            } else {
                let mut out = OutWriter;
                Ok(documents::read(&settings, &db, &mut out, &args.files).await?)
            }
        }
        "find" => {
            let mut out = OutWriter;
            Ok(documents::find(
                &settings,
                &mut out,
                &args.words.join(" "),
                args.limit,
            )?)
        }
        "ask" => {
            if let Some(reason) = blocked(&db)? {
                print_line(&reason);
                Ok(1)
            } else {
                let question = args.question.join(" ");
                let mut out = OutWriter;
                Ok(documents::ask(
                    &settings,
                    &db,
                    &mut out,
                    &question,
                    &args.document,
                )
                .await?)
            }
        }
        "documents" => {
            let mut out = OutWriter;
            Ok(documents::show(
                &settings,
                &mut out,
                args.id.as_deref(),
                args.page,
                args.remove,
            )?)
        }
        "benchmark" => benchmark(&settings, &db, &args).await,
        "pause" => {
            print_line(&control.pause(args.provider.as_deref())?);
            Ok(0)
        }
        "resume" => {
            print_line(&control.resume(args.provider.as_deref())?);
            Ok(0)
        }
        "deliver" => {
            print_line(
                &control
                    .deliver(
                        args.id.as_deref().unwrap_or(""),
                        args.branch.as_deref(),
                        Some(args.push),
                    )
                    .await?,
            );
            Ok(0)
        }
        "stop" => {
            print_line(&control.stop().await?);
            Ok(0)
        }
        "approve" => {
            print_line(&control.approve(args.id.as_deref().unwrap_or(""))?);
            Ok(0)
        }
        "reject" => {
            print_line(&control.reject(args.id.as_deref().unwrap_or(""))?);
            Ok(0)
        }
        "retry" => {
            print_line(&control.retry(args.id.as_deref().unwrap_or(""))?);
            Ok(0)
        }
        "cancel" => {
            print_line(&control.cancel(args.id.as_deref().unwrap_or(""))?);
            Ok(0)
        }
        other => Err(CliError::Other(format!("unknown command: {other}"))),
    };
    drop(control);
    if let Ok(database) = Rc::try_unwrap(db) {
        let _ = database.close();
    }
    outcome
}

pub async fn main_with(argv: &[String]) -> i32 {
    let args = match parse(argv) {
        Ok(args) => args,
        Err(exit) => {
            if let Some(out) = exit.stdout {
                write_stdout(&out);
            }
            if let Some(err) = exit.stderr {
                let mut stderr = io::stderr().lock();
                let _ = stderr.write_all(err.as_bytes());
            }
            return exit.code;
        }
    };
    let settings = match config::load(None) {
        Ok(settings) => settings,
        Err(error) => {
            print_line(&format!("Error: {error}"));
            return 1;
        }
    };
    match dispatch(settings, args).await {
        Ok(code) => code,
        Err(error) => {
            print_line(&format!("Error: {}", error_text(&error)));
            1
        }
    }
}

/// Python's `FileNotFoundError` says `[Errno 2] No such file or directory: 'program'`; the workspace
/// errors wrap the same failure with the program name and OS message, so make them read the same.
fn error_text(error: &CliError) -> String {
    let text = error.to_string();
    if let Some((head, rest)) = text.split_once("could not be started: ") {
        if let Some((program, detail)) = rest.split_once(": ") {
            if detail.starts_with("No such file or directory") {
                let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
                return format!(
                    "{head}could not be started: [Errno 2] No such file or directory: '{program}'"
                );
            }
        }
    }
    text
}

pub async fn main() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    main_with(&argv).await
}
