//! Python module: `conventions.py`.
//!
//! How the office names branches, commits and pull requests: GitHub Flow with Conventional Commits.
//!
//! The names are derived by rules, not asked from a model, so they are right even when an agent forgets about them.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use fancy_regex::Regex as FancyRegex;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::compat;
use crate::github::Review;
use crate::models::{
    AgentDef, Author, ChangeType, Decision, Job, Task, TaskContract, TaskKind, TaskState,
    ValidationReport,
};
use crate::orchestrator::forms::Judgement;
use crate::security::protected::redact;

pub const MAX_SUBJECT: usize = 72;
static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?i)(feat|fix|refactor|docs|test|chore)(\([\w./-]+\))?!?:\s+(.+)")
        .expect("prefix pattern")
});
const VERBS: &[(ChangeType, &[&str])] = &[
    (
        ChangeType::Fix,
        &["fix", "repair", "correct", "resolve", "prevent", "handle"],
    ),
    (ChangeType::Docs, &["document", "describe", "explain"]),
    (
        ChangeType::Refactor,
        &[
            "refactor",
            "simplify",
            "rename",
            "restructure",
            "extract",
            "move",
            "split",
            "clean",
        ],
    ),
    (ChangeType::Test, &["test"]),
    (ChangeType::Chore, &["upgrade", "bump", "configure"]),
];
static CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[,;:]? (?:so that|such that|because|which|while|when|unless|if)\b|[,;:] ")
        .expect("clause pattern")
});
const LOOSE: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "in", "into", "is",
    "it", "of", "on", "or", "so", "than", "that", "the", "their", "this", "to", "with",
];
static DOCS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)docs?/|\.(md|rst|adoc)$").expect("docs pattern"));
static TESTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)tests?/|(^|/)test_|[._]test\.").expect("tests pattern")
});
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-z0-9]+").expect("word pattern"));
static HARMLESS: LazyLock<FancyRegex> = LazyLock::new(|| {
    FancyRegex::new(r"([@#]|\b[Gg][Hh]-)(?=\w)").expect("harmless pattern")
});

/// One task that changes files, with the subject of its commit, who reviewed it, and its last validation.
pub type Work = (Task, String, Option<String>, Option<ValidationReport>);

/// Never empty, without keys, and without control characters, which git and terminals could take for something else.
/// All names of branches and commits are made of it.
pub fn first_line(text: &str) -> String {
    let redacted = redact(text);
    let trimmed = redacted.trim();
    let line = compat::splitlines(trimmed).into_iter().next().unwrap_or("");
    let cleaned: String = line
        .chars()
        .map(|ch| if compat::is_printable(ch) { ch } else { ' ' })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        "change".to_string()
    } else {
        joined
    }
}

/// The whole clauses that fit, or if not even one does, the words that fit, without a loose end such as "in the".
pub fn shorten(line: &str, limit: usize) -> String {
    if line.chars().count() <= limit {
        return line.to_string();
    }
    let upto: String = line.chars().take(limit + 1).collect();
    let kept = match upto.rsplit_once(' ') {
        Some((left, _)) => left,
        None => upto.as_str(),
    };
    let mut end = None;
    for found in CLAUSE.find_iter(kept) {
        if kept[..found.start()].split_whitespace().count() > 2 {
            end = Some(found.start());
        }
    }
    let prefix = match end {
        Some(index) => &kept[..index],
        None => kept,
    };
    let mut words: Vec<&str> = prefix.split_whitespace().collect();
    while words.len() > 1 {
        let last = words[words.len() - 1]
            .to_lowercase()
            .trim_end_matches(|ch| matches!(ch, ',' | ';' | ':'))
            .to_string();
        if LOOSE.contains(&last.as_str()) {
            words.pop();
        } else {
            break;
        }
    }
    let joined = words.join(" ");
    let trimmed = joined.trim_end_matches(|ch| matches!(ch, ',' | ';' | ':'));
    trimmed.chars().take(limit).collect()
}

/// What the contract says, else what the changed files show, else what the first word of the objective suggests.
pub fn change_type<P: AsRef<str>>(contract: &TaskContract, paths: &[P]) -> ChangeType {
    if let Some(change) = contract.change {
        return change;
    }
    let line = first_line(&contract.objective);
    if let Some(found) = PREFIX.captures(&line) {
        let kind = found.get(1).expect("type group").as_str().to_lowercase();
        return kind.parse::<ChangeType>().expect("prefix type");
    }
    if !paths.is_empty() && paths.iter().all(|path| DOCS.is_match(path.as_ref())) {
        return ChangeType::Docs;
    }
    if contract.kind == TaskKind::Test
        || (!paths.is_empty() && paths.iter().all(|path| TESTS.is_match(path.as_ref())))
    {
        return ChangeType::Test;
    }
    if contract.kind == TaskKind::Document {
        return ChangeType::Docs;
    }
    let line = first_line(&contract.objective);
    let verb = line
        .split_whitespace()
        .next()
        .unwrap_or("change")
        .to_lowercase()
        .trim_end_matches(|ch| matches!(ch, ':' | ','))
        .to_string();
    for (kind, verbs) in VERBS {
        if verbs.contains(&verb.as_str()) {
            return *kind;
        }
    }
    ChangeType::Feat
}

/// Code comes before tests, tests before texts, and lock files come last. Lower numbers are read first.
pub fn importance(path: &str) -> i32 {
    if path.ends_with(".lock")
        || path.ends_with("-lock.json")
        || path.ends_with(".min.js")
        || path.ends_with(".svg")
    {
        return 3;
    }
    if DOCS.is_match(path) {
        2
    } else if TESTS.is_match(path) {
        1
    } else {
        0
    }
}

fn python_is_upper_char(ch: char) -> bool {
    ch.is_uppercase()
}

fn python_is_lower_char(ch: char) -> bool {
    ch.is_lowercase()
}

fn python_isupper(text: &str) -> bool {
    let mut cased = false;
    for ch in text.chars() {
        if python_is_upper_char(ch) {
            cased = true;
        } else if python_is_lower_char(ch) {
            return false;
        }
    }
    cased
}

fn python_islower(text: &str) -> bool {
    let mut cased = false;
    for ch in text.chars() {
        if python_is_lower_char(ch) {
            cased = true;
        } else if python_is_upper_char(ch) {
            return false;
        }
    }
    cased
}

/// The first line of a commit message, at most MAX_SUBJECT characters long.
pub fn subject<P: AsRef<str>>(contract: &TaskContract, paths: &[P]) -> String {
    let mut line = first_line(&contract.objective);
    let mut scope = String::new();
    if let Some(found) = PREFIX.captures(&line) {
        scope = found.get(2).map(|part| part.as_str()).unwrap_or("").to_string();
        line = found.get(3).expect("subject group").as_str().to_string();
    }
    let stripped = line.trim_end_matches('.');
    let mut words: Vec<String> = stripped
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if words.is_empty() {
        words.push("change".to_string());
    }
    let first = words[0].chars().next();
    if let Some(first_char) = first {
        let rest = &words[0][first_char.len_utf8()..];
        if python_isupper(&first_char.to_string()) && python_islower(rest) {
            words[0] = words[0].to_lowercase();
        }
    }
    let text = format!("{}{}: ", change_type(contract, paths), scope);
    let limit = MAX_SUBJECT.saturating_sub(text.chars().count());
    format!("{text}{}", shorten(&words.join(" "), limit))
}

/// Lower case words joined by hyphens; whole words only, never empty.
pub fn slug(text: &str, limit: Option<usize>) -> String {
    let limit = limit.unwrap_or(48);
    let lowered = text
        .to_lowercase()
        .replace('ä', "ae")
        .replace('ö', "oe")
        .replace('ü', "ue")
        .replace('ß', "ss");
    let plain: String = lowered.nfkd().filter(|ch| ch.is_ascii()).collect();
    let mut out = String::new();
    for found in WORD.find_iter(&plain) {
        let word = found.as_str();
        if out.chars().count() + word.len() >= limit {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        "change".to_string()
    } else {
        out
    }
}

pub fn branch_name<P: AsRef<str>>(contract: &TaskContract, paths: &[P]) -> String {
    branch(change_type(contract, paths), &contract.objective)
}

pub fn branch(kind: ChangeType, objective: &str) -> String {
    let mut line = first_line(objective);
    if let Some(found) = PREFIX.captures(&line) {
        line = found.get(3).expect("branch group").as_str().to_string();
    }
    format!("{kind}/{}", slug(&shorten(&line, 48), None))
}

/// The type of a pull request with several commits: what matters most to whoever reads the history.
pub fn leading_type<I, T>(types: I) -> ChangeType
where
    I: IntoIterator<Item = T>,
    T: std::borrow::Borrow<ChangeType>,
{
    let present: HashSet<ChangeType> = types.into_iter().map(|kind| *kind.borrow()).collect();
    for kind in ChangeType::ALL {
        if present.contains(kind) {
            return *kind;
        }
    }
    ChangeType::Chore
}

fn python_title(text: &str) -> String {
    let mut out = String::new();
    let mut previous_cased = false;
    for ch in text.chars() {
        if ch.is_uppercase() || ch.is_lowercase() {
            if previous_cased {
                out.extend(ch.to_lowercase());
            } else {
                out.extend(ch.to_uppercase());
            }
            previous_cased = true;
        } else {
            out.push(ch);
            previous_cased = false;
        }
    }
    out
}

/// How an agent signs its work where agents may be named.
///
/// `.invalid` is reserved, so the address can never belong to somebody or be linked to an account on GitHub.
pub fn author(agent: &AgentDef) -> Author {
    let model = if agent.model == "default" {
        &agent.provider
    } else {
        &agent.model
    };
    Author {
        name: format!("{} ({model})", python_title(&agent.id.replace('-', " "))),
        email: format!("{}@ai-council.invalid", agent.id),
    }
}

pub fn merge_message<P: AsRef<str>>(
    contract: &TaskContract,
    paths: &[P],
    reviewer: Option<&Author>,
) -> String {
    let text = format!("Merge branch '{}'", branch_name(contract, paths));
    if let Some(reviewer) = reviewer {
        format!("{text}\n\nReviewed-by: {reviewer}")
    } else {
        text
    }
}

/// The text for the pull request of a job, without the title. `work`: each task that changes files, with the
/// subject of its commit, who reviewed it, and its last validation. Agents are only mentioned if the job may name them.
pub fn pull_request(job: &Job, work: &[Work], decisions: &[Decision]) -> String {
    let mut lines = vec![
        job.objective.trim().to_string(),
        String::new(),
        "## Changes".to_string(),
        String::new(),
    ];
    let mut checks: Vec<(String, bool)> = Vec::new();
    for (task, line, reviewer, report) in work {
        if task.state != TaskState::Completed {
            continue;
        }
        let by = if job.github {
            let agent = task.agent_id.as_deref().unwrap_or("None");
            let reviewed = match reviewer.as_deref() {
                Some(name) if !name.is_empty() => format!(", reviewed by {name}"),
                _ => String::new(),
            };
            format!(" ({agent}{reviewed})")
        } else {
            String::new()
        };
        lines.push(format!("- {}{by}", harmless(line)));
        if let Some(report) = report {
            for command in &report.commands {
                if let Some(found) = checks
                    .iter_mut()
                    .find(|(run, _)| *run == command.run)
                {
                    found.1 = command.passed;
                } else {
                    checks.push((command.run.clone(), command.passed));
                }
            }
        }
    }
    if !checks.is_empty() {
        lines.push(String::new());
        lines.push("## Checks".to_string());
        lines.push(String::new());
        for (run, ok) in &checks {
            lines.push(format!("- [{}] `{run}`", if *ok { "x" } else { " " }));
        }
    }
    if !decisions.is_empty() {
        lines.push(String::new());
        lines.push("## Decisions".to_string());
        lines.push(String::new());
        for decision in decisions {
            let by = if job.github {
                format!(" ({})", decision.author)
            } else {
                String::new()
            };
            lines.push(format!(
                "- **{}**{by}: {}",
                harmless(&decision.title),
                harmless(&decision.body)
            ));
        }
    }
    let left: Vec<&str> = work
        .iter()
        .filter(|(task, _, _, _)| task.state != TaskState::Completed)
        .map(|(_, line, _, _)| line.as_str())
        .collect();
    if !left.is_empty() {
        lines.push(String::new());
        lines.push("## Not included".to_string());
        lines.push(String::new());
        for line in left {
            lines.push(format!("- {}", harmless(line)));
        }
    }
    if job.github {
        lines.push(String::new());
        lines.push(format!(
            "Made by the agents of AI-Council, job {}.",
            job.id
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Text of an agent for GitHub, in which `@name` notifies nobody and `#1` and `GH-1` refer to nothing.
pub fn harmless(text: &str) -> String {
    let mut out = String::new();
    let mut last = 0;
    let mut pos = 0;
    while let Some(found) = HARMLESS
        .find_from_pos(text, pos)
        .expect("search harmless text")
    {
        let start = found.start();
        let end = found.end();
        out.push_str(&text[last..start]);
        out.push_str(&text[start..end]);
        out.push('\u{200b}');
        last = end;
        pos = end;
    }
    out.push_str(&text[last..]);
    out
}

/// The comment with which a senior agent, `by`, decides about a pull request.
pub fn judgement(by: &str, found: &Judgement, review: Option<&Review>) -> String {
    let title = match found.decision.as_str() {
        "merge" => "Approved",
        "merge_after_fixes" => "Approved, to be merged after corrections",
        "show_fixes" => "Corrections needed",
        "person" => "A person should decide",
        _ => panic!("unknown judgement decision"),
    };
    let mut lines = vec![
        format!("**{title}** by {by}, senior agent"),
        String::new(),
        harmless(&found.reason),
    ];
    let mut known: HashMap<i64, &crate::github::Comment> = HashMap::new();
    if let Some(review) = review {
        for comment in &review.comments {
            known.insert(comment.id, comment);
        }
    }
    let opinions: Vec<_> = found
        .comments
        .iter()
        .filter(|opinion| known.contains_key(&opinion.id))
        .collect();
    if !opinions.is_empty() {
        lines.push(String::new());
        lines.push("What Copilot said:".to_string());
        lines.push(String::new());
        for opinion in opinions {
            let comment = known[&opinion.id];
            let line = comment
                .line
                .filter(|line| *line != 0)
                .map(|line| line.to_string())
                .unwrap_or_else(|| "?".to_string());
            let place = format!("[{}:{}]({})", comment.path, line, comment.url);
            lines.push(format!(
                "- {place}: {}. {}",
                if opinion.valid { "valid" } else { "not valid" },
                harmless(&opinion.reason)
            ));
        }
    }
    if !found.fixes.is_empty() {
        lines.push(String::new());
        lines.push("Corrections:".to_string());
        lines.push(String::new());
        for fix in &found.fixes {
            lines.push(format!("- {}", harmless(&fix.title)));
        }
    }
    lines.join("\n")
}
