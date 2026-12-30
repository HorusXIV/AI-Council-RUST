//! Python module: `benchmark/results.py`.
//!
//! Results of the benchmark: one line of JSON for each run, and what they say together.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::result::Result as StdResult;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::compat;
use crate::models::parse;

fn deserialize_run<'de, D: Deserializer<'de>>(deserializer: D) -> StdResult<i64, D::Error> {
    let value = i64::deserialize(deserializer)?;
    if value < 1 {
        return Err(de::Error::custom(
            "Input should be greater than or equal to 1",
        ));
    }
    Ok(value)
}

/// One way to work on one task, once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Result {
    pub task: String,
    pub setup: String,
    #[serde(deserialize_with = "deserialize_run")]
    pub run: i64,
    /// when it ended
    pub at: f64,
    /// the models that worked, for a person
    #[serde(default)]
    pub model: String,
    /// the tests that nobody saw passed
    pub solved: bool,
    /// there was a result that its author or the office took for finished
    pub delivered: bool,
    /// why it is not solved
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub seconds: f64,
    /// the first validation passed; None: there was none
    #[serde(default)]
    pub first_pass: Option<bool>,
    /// validations after the first one
    #[serde(default)]
    pub repairs: i64,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub premium_turns: i64,
    /// times that a senior helped a junior
    #[serde(default)]
    pub advice: i64,
    /// between agents
    #[serde(default)]
    pub messages: i64,
    #[serde(default)]
    pub asked_person: i64,
}

impl Default for Result {
    fn default() -> Self {
        Result {
            task: String::new(),
            setup: String::new(),
            run: 1,
            at: 0.0,
            model: String::new(),
            solved: false,
            delivered: false,
            detail: String::new(),
            seconds: 0.0,
            first_pass: None,
            repairs: 0,
            requests: 0,
            input_tokens: 0,
            output_tokens: 0,
            premium_turns: 0,
            advice: 0,
            messages: 0,
            asked_person: 0,
        }
    }
}

/// Add a line, and the folder and file if they are missing. The line is complete on disk when this returns.
pub fn append<R: Borrow<Result>>(file: &Path, result: R) -> io::Result<()> {
    let result = result.borrow();
    if let Some(parent) = file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut handle = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(file)?;
    let mut data = Vec::new();
    handle.read_to_end(&mut data)?;
    let keep = data
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    handle.set_len(keep as u64)?;
    handle.seek(SeekFrom::Start(keep as u64))?;
    let line = serde_json::to_string(result).map_err(io::Error::other)?;
    handle.write_all(line.as_bytes())?;
    handle.write_all(b"\n")?;
    handle.flush()?;
    handle.sync_all()?;
    Ok(())
}

fn normalize_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

/// All results in the order of the file; [] if there is none. If a task, setup and run is there several times, only
/// the last one counts, at the place of the first. A last line without a newline at its end is from a run that was cut
/// off and is ignored; any other line that is no Result is a ValueError with the number of the line.
pub fn read(file: &Path) -> StdResult<Vec<Result>, String> {
    if !file.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(file).map_err(|error| error.to_string())?;
    let mut text = normalize_newlines(&raw);
    if !text.ends_with('\n') {
        let cut = text.rfind('\n').map_or(0, |index| index + 1);
        text.truncate(cut);
    }
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let body = &text[..text.len() - 1];
    let mut results: Vec<Result> = Vec::new();
    let mut positions: HashMap<(String, String, i64), usize> = HashMap::new();
    for (index, line) in body.split('\n').enumerate() {
        let number = index + 1;
        let value: Value =
            serde_json::from_str(line).map_err(|error| format!("line {number}: {error}"))?;
        let result: Result =
            parse(value).map_err(|error| format!("line {number}: {error}"))?;
        let key = (result.task.clone(), result.setup.clone(), result.run);
        if let Some(&position) = positions.get(&key) {
            results[position] = result;
        } else {
            positions.insert(key, results.len());
            results.push(result);
        }
    }
    Ok(results)
}

/// The range from 0 to 1 that contains the real rate with 95 % confidence, by Wilson (z = 1.96, without correction).
/// Without runs it is (0, 1).
pub fn interval(solved: i64, runs: i64) -> (f64, f64) {
    if runs == 0 {
        return (0.0, 1.0);
    }
    let z = 1.96_f64;
    let runs = runs as f64;
    let p = solved as f64 / runs;
    let denom = 1.0 + z * z / runs;
    let center = (p + z * z / (2.0 * runs)) / denom;
    let margin = z * (p * (1.0 - p) / runs + z * z / (4.0 * runs * runs)).sqrt() / denom;
    ((center - margin).max(0.0), (center + margin).min(1.0))
}

const UNEQUAL: &str =
    "Not every setup worked on the same tasks as often, so the numbers cannot be compared directly.";

/// A report in Markdown. Setups are shown in the order of `setups`, others after them by name; setups without a
/// result are left out.
pub fn compare<I, R>(results: I, setups: &[&str]) -> String
where
    I: IntoIterator<Item = R>,
    R: Borrow<Result>,
{
    let results: Vec<Result> = results
        .into_iter()
        .map(|result| result.borrow().clone())
        .collect();
    if results.is_empty() {
        return "No results yet.\n".to_string();
    }
    let groups = group(&results);
    let ordered = setup_order(&groups, setups);
    let mut lines: Vec<String> = Vec::new();
    if unequal(&groups, &ordered) {
        lines.push(UNEQUAL.to_string());
        lines.push(String::new());
    }
    lines.extend(setup_table(&groups, &ordered));
    lines.push(String::new());
    lines.extend(task_table(&groups, &ordered));
    if uncertain(&groups, &ordered) {
        lines.push(String::new());
        lines.push("Nothing is certain yet: the ranges overlap.".to_string());
    }
    let unsolved: Vec<&Result> = results.iter().filter(|result| !result.solved).collect();
    if !unsolved.is_empty() {
        lines.push(String::new());
        lines.push("## Not solved".to_string());
        lines.push(String::new());
        for result in unsolved {
            lines.push(unsolved_line(result));
        }
    }
    lines.join("\n") + "\n"
}

fn group(results: &[Result]) -> BTreeMap<String, Vec<Result>> {
    let mut groups: BTreeMap<String, Vec<Result>> = BTreeMap::new();
    for result in results {
        groups
            .entry(result.setup.clone())
            .or_default()
            .push(result.clone());
    }
    groups
}

fn setup_order(groups: &BTreeMap<String, Vec<Result>>, setups: &[&str]) -> Vec<String> {
    let mut listed: Vec<String> = Vec::new();
    for name in setups {
        if groups.contains_key(*name) && !listed.iter().any(|item| item == name) {
            listed.push((*name).to_string());
        }
    }
    let mut rest: Vec<String> = groups
        .keys()
        .filter(|name| !listed.contains(name))
        .cloned()
        .collect();
    rest.sort();
    listed.extend(rest);
    listed
}

fn unequal(groups: &BTreeMap<String, Vec<Result>>, ordered: &[String]) -> bool {
    if ordered.len() < 2 {
        return false;
    }
    let mut counts = Vec::new();
    for setup in ordered {
        let mut count: BTreeMap<String, usize> = BTreeMap::new();
        for result in &groups[setup] {
            *count.entry(result.task.clone()).or_insert(0) += 1;
        }
        counts.push(count);
    }
    counts[1..].iter().any(|count| *count != counts[0])
}

fn uncertain(groups: &BTreeMap<String, Vec<Result>>, ordered: &[String]) -> bool {
    if ordered.len() < 2 {
        return false;
    }
    let ranges: Vec<(f64, f64)> = ordered
        .iter()
        .map(|setup| {
            let runs = &groups[setup];
            let solved = runs.iter().filter(|run| run.solved).count() as i64;
            interval(solved, runs.len() as i64)
        })
        .collect();
    for i in 0..ranges.len() {
        for j in (i + 1)..ranges.len() {
            if !overlaps(ranges[i], ranges[j]) {
                return false;
            }
        }
    }
    true
}

fn overlaps(first: (f64, f64), second: (f64, f64)) -> bool {
    first.0 <= second.1 && second.0 <= first.1
}

fn setup_table(groups: &BTreeMap<String, Vec<Result>>, ordered: &[String]) -> Vec<String> {
    let header = [
        "Setup",
        "Solved",
        "95 % range",
        "Finished but wrong",
        "First check passed",
        "Repairs",
        "Premium turns",
        "Tokens",
        "Time",
        "Messages",
        "Advice",
        "Asked you",
    ];
    let header: Vec<String> = header.iter().map(|cell| (*cell).to_string()).collect();
    let separator: Vec<String> = vec!["---".to_string(); header.len()];
    let mut lines = vec![row(&header), row(&separator)];
    for setup in ordered {
        lines.push(setup_row(setup, &groups[setup]));
    }
    lines
}

fn setup_row(setup: &str, runs: &[Result]) -> String {
    let solved = runs.iter().filter(|run| run.solved).count() as i64;
    let count = runs.len() as i64;
    let (low, high) = interval(solved, count);
    let checked: Vec<&Result> = runs
        .iter()
        .filter(|run| run.first_pass.is_some())
        .collect();
    let cells = vec![
        cell(setup),
        format!(
            "{solved} of {count} ({} %)",
            compat::round_half_even(100.0 * solved as f64 / count as f64)
        ),
        format!(
            "{}-{} %",
            compat::round_half_even(100.0 * low),
            compat::round_half_even(100.0 * high)
        ),
        runs.iter()
            .filter(|run| run.delivered && !run.solved)
            .count()
            .to_string(),
        format!(
            "{} of {}",
            checked
                .iter()
                .filter(|run| run.first_pass == Some(true))
                .count(),
            checked.len()
        ),
        mean(runs, |run| run.repairs as f64),
        mean(runs, |run| run.premium_turns as f64),
        tokens(
            runs.iter()
                .map(|run| (run.input_tokens + run.output_tokens) as f64)
                .sum::<f64>()
                / count as f64,
        ),
        time(runs.iter().map(|run| run.seconds).sum::<f64>() / count as f64),
        mean(runs, |run| run.messages as f64),
        mean(runs, |run| run.advice as f64),
        mean(runs, |run| run.asked_person as f64),
    ];
    row(&cells)
}

fn mean<F: Fn(&Result) -> f64>(runs: &[Result], value: F) -> String {
    let total: f64 = runs.iter().map(value).sum();
    format!("{:.1}", total / runs.len() as f64)
}

fn tokens(count: f64) -> String {
    if count >= 1_000_000.0 {
        format!("{:.1} M", count / 1_000_000.0)
    } else if count >= 1_000.0 {
        format!("{:.0} k", count / 1_000.0)
    } else {
        format!("{:.0}", count)
    }
}

fn time(seconds: f64) -> String {
    if seconds >= 60.0 {
        format!("{:.1} min", seconds / 60.0)
    } else {
        format!("{:.0} s", seconds)
    }
}

fn task_table(groups: &BTreeMap<String, Vec<Result>>, ordered: &[String]) -> Vec<String> {
    let tasks: BTreeSet<String> = groups
        .values()
        .flat_map(|runs| runs.iter().map(|result| result.task.clone()))
        .collect();
    let mut header = vec!["Task".to_string()];
    header.extend(ordered.iter().map(|setup| cell(setup)));
    let mut lines = vec![
        row(&header),
        row(&vec!["---".to_string(); ordered.len() + 1]),
    ];
    for task in tasks {
        let mut cells = vec![cell(&task)];
        for setup in ordered {
            let runs: Vec<&Result> = groups[setup]
                .iter()
                .filter(|result| result.task == task)
                .collect();
            if runs.is_empty() {
                cells.push("-".to_string());
            } else {
                let solved = runs.iter().filter(|run| run.solved).count();
                cells.push(format!("{solved} of {}", runs.len()));
            }
        }
        lines.push(row(&cells));
    }
    lines
}

fn row(cells: &[String]) -> String {
    format!("| {} |", cells.join(" | "))
}

fn cell(text: &str) -> String {
    clean(text).replace('|', "\\|")
}

fn clean(text: &str) -> String {
    let replaced: String = text
        .chars()
        .map(|ch| if compat::is_printable(ch) { ch } else { ' ' })
        .collect();
    replaced
        .split(' ')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn unsolved_line(result: &Result) -> String {
    let detail: String = clean(&result.detail).chars().take(200).collect();
    format!(
        "- {}, {}, run {}: {detail}",
        clean(&result.task),
        clean(&result.setup),
        result.run
    )
}
