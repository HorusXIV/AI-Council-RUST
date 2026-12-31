//! Python module: `cli/views.py`.
//!
//! What the CLI shows. Every function reads the database and returns plain text. Tables are laid out with
//! `comfy-table`; when the caller asks for colours, plain ANSI sequences are added afterwards.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use comfy_table::presets::UTF8_FULL;
use comfy_table::{Cell, ContentArrangement, Table};
use unicode_width::UnicodeWidthChar;

use crate::adapters::allowances::Allowances;
use crate::compat;
use crate::config::Settings;
use crate::db::{Database, DbError, Row};
use crate::models::{now, Budget, Pull, PullState, Task, TaskState};
use crate::orchestrator::providers::Providers;
use crate::orchestrator::pull_requests::{doing, Pulls, OVER};
use crate::orchestrator::store::{StoreError, TaskStore};

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(StoreError),
    #[error(transparent)]
    Pull(#[from] crate::orchestrator::pull_requests::PullError),
    #[error("{0}")]
    NotFound(String),
}

impl From<StoreError> for ViewError {
    // Present so that the NotFound conversion below can be used explicitly; the #[from] attribute on
    // the Store variant is replaced by this implementation.
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound(message) => ViewError::NotFound(message),
            other => ViewError::Store(other),
        }
    }
}

/// How a view is rendered. Defaults are what a normal 100-column terminal without colours shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderOptions {
    pub width: usize,
    pub colors: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            width: 100,
            colors: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Bold,
    Dim,
    Red,
    Yellow,
}

impl Style {
    fn code(self) -> &'static str {
        match self {
            Style::Bold => "1",
            Style::Dim => "2",
            Style::Red => "31",
            Style::Yellow => "33",
        }
    }
}

#[derive(Clone, Debug)]
struct Span {
    text: String,
    style: Option<Style>,
}

impl Span {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: None,
        }
    }

    fn styled(text: impl Into<String>, style: Option<Style>) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

#[derive(Clone, Debug)]
struct CellText {
    text: String,
    style: Option<Style>,
}

impl CellText {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: None,
        }
    }

    fn styled(text: impl Into<String>, style: Option<Style>) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

struct TableData {
    header: Vec<String>,
    rows: Vec<Vec<CellText>>,
}

impl TableData {
    fn new(header: &[&str]) -> Self {
        Self {
            header: header.iter().map(|name| (*name).to_string()).collect(),
            rows: Vec::new(),
        }
    }

    fn add_row(&mut self, row: Vec<CellText>) {
        self.rows.push(row);
    }
}

enum Block {
    Table(TableData),
    /// Logical lines; each line may contain several styled spans.
    Lines(Vec<Vec<Span>>),
}

struct Doc {
    blocks: Vec<Block>,
}

impl Doc {
    fn new() -> Self {
        Self { blocks: Vec::new() }
    }

    fn table(&mut self, table: TableData) {
        self.blocks.push(Block::Table(table));
    }

    fn line(&mut self, spans: Vec<Span>) {
        self.blocks.push(Block::Lines(vec![spans]));
    }

    fn lines(&mut self, lines: Vec<Vec<Span>>) {
        self.blocks.push(Block::Lines(lines));
    }

    fn render(&self, options: &RenderOptions) -> String {
        let colors = options.colors && std::env::var_os("NO_COLOR").is_none();
        let width = options.width.max(1);
        let mut blocks: Vec<String> = Vec::new();
        for block in &self.blocks {
            match block {
                Block::Table(table) => blocks.push(render_table(table, width, colors)),
                Block::Lines(lines) => {
                    blocks.push(render_lines(lines, width, colors));
                }
            }
        }
        blocks.join("\n")
    }
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if compat::is_printable(ch) || ch == '\n' {
                ch
            } else {
                ' '
            }
        })
        .collect()
}

fn first_line(text: &str) -> String {
    text.split_once('\n').map_or(text, |(first, _)| first).to_string()
}

fn style_span(text: &str, style: Option<Style>, colors: bool) -> String {
    if colors {
        if let Some(style) = style {
            if !text.is_empty() {
                return format!("\x1b[{}m{text}\x1b[0m", style.code());
            }
        }
    }
    text.to_string()
}

fn render_table(table: &TableData, width: usize, colors: bool) -> String {
    let mut built = Table::new();
    built.load_preset(UTF8_FULL);
    built.set_content_arrangement(ContentArrangement::Dynamic);
    built.set_width(width.min(u16::MAX as usize) as u16);
    built.set_header(table.header.iter().map(|name| Cell::new(name)));
    for row in &table.rows {
        built.add_row(row.iter().map(|cell| Cell::new(&cell.text)));
    }
    let lines: Vec<String> = built.lines().collect();
    if !colors || table.rows.is_empty() {
        return lines.join("\n");
    }

    // Add ANSI codes after the table has been laid out, so that comfy-table measures plain text only.
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut in_header = true;
    let mut data_row = 0usize;
    for line in lines {
        if line.starts_with('┌') {
            in_header = true;
            out.push(line);
            continue;
        }
        if line.starts_with('╞') {
            in_header = false;
            data_row = 0;
            out.push(line);
            continue;
        }
        if line.starts_with('├') {
            data_row += 1;
            out.push(line);
            continue;
        }
        if line.starts_with('│') && !in_header {
            let styles = table.rows.get(data_row);
            out.push(color_table_line(&line, styles, colors));
            continue;
        }
        out.push(line);
    }
    out.join("\n")
}

fn color_table_line(line: &str, styles: Option<&Vec<CellText>>, colors: bool) -> String {
    let Some(styles) = styles else {
        return line.to_string();
    };
    if let Some((_, _)) = line.split_once('┆') {
        let mut pieces: Vec<String> = Vec::new();
        for (index, segment) in line.split('┆').enumerate() {
            pieces.push(color_segment(segment, styles.get(index), colors, index == 0));
        }
        pieces.join("┆")
    } else {
        color_segment(line, styles.first(), colors, true)
    }
}

fn color_segment(segment: &str, cell: Option<&CellText>, colors: bool, first: bool) -> String {
    let Some(cell) = cell else {
        return segment.to_string();
    };
    let Some(style) = cell.style else {
        return segment.to_string();
    };
    if !colors {
        return segment.to_string();
    }
    // The outer vertical bars belong to the border. Keep them outside the escape sequence.
    let left_bar = if first && segment.starts_with('│') { 3 } else { 0 };
    let right_bar = if segment.ends_with('│') { 3 } else { 0 };
    if segment.len() < left_bar + right_bar {
        return segment.to_string();
    }
    let prefix = &segment[..left_bar];
    let suffix = &segment[segment.len() - right_bar..];
    let middle = &segment[left_bar..segment.len() - right_bar];
    let trimmed = middle.trim();
    if trimmed.is_empty() {
        return segment.to_string();
    }
    let start = middle.find(trimmed).unwrap_or(0);
    let end = start + trimmed.len();
    format!(
        "{prefix}{}{}{}{suffix}",
        &middle[..start],
        style_span(trimmed, Some(style), colors),
        &middle[end..]
    )
}

fn char_width(ch: char) -> usize {
    ch.width().unwrap_or(0)
}

fn render_lines(lines: &[Vec<Span>], width: usize, colors: bool) -> String {
    let mut out: Vec<String> = Vec::new();
    for spans in lines {
        let mut chars: Vec<(char, Option<Style>)> = Vec::new();
        for span in spans {
            for ch in span.text.chars() {
                if compat::is_printable(ch) {
                    chars.push((ch, span.style));
                } else if ch == '\n' {
                    // handled by the caller normally; keep as space if it slips through
                    chars.push((' ', span.style));
                } else {
                    chars.push((' ', span.style));
                }
            }
        }
        if chars.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut line: Vec<(char, Option<Style>)> = Vec::new();
        let mut used = 0usize;
        for (ch, style) in chars {
            let w = char_width(ch);
            if used + w > width && !line.is_empty() {
                out.push(render_char_line(&line, colors));
                line.clear();
                used = 0;
            }
            if w > width && line.is_empty() {
                // A single wide character in a one-column space: still emit something without exceeding width.
                continue;
            }
            line.push((ch, style));
            used += w;
        }
        if !line.is_empty() {
            out.push(render_char_line(&line, colors));
        }
    }
    out.join("\n")
}

fn render_char_line(line: &[(char, Option<Style>)], colors: bool) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index < line.len() {
        let style = line[index].1;
        let mut text = String::new();
        while index < line.len() && line[index].1 == style {
            text.push(line[index].0);
            index += 1;
        }
        out.push_str(&style_span(&text, style, colors));
    }
    out
}

fn state_style(state: TaskState) -> Option<Style> {
    match state {
        TaskState::NeedsHelp | TaskState::NeedsApproval | TaskState::Failed => Some(Style::Red),
        TaskState::Pending
        | TaskState::WaitingMessage
        | TaskState::WaitingDependency
        | TaskState::WaitingQuota
        | TaskState::Reviewing
        | TaskState::Validating => Some(Style::Yellow),
        _ => None,
    }
}

/// The state as text with its colour.
pub fn state_text(state: TaskState) -> String {
    state.as_str().to_string()
}

fn state_cell(state: TaskState) -> CellText {
    CellText::styled(state.as_str(), state_style(state))
}

fn state_counts(tasks: &[Task]) -> String {
    let mut counts: HashMap<TaskState, usize> = HashMap::new();
    for state in TaskState::ALL {
        counts.insert(*state, 0);
    }
    for task in tasks {
        *counts.entry(task.state).or_insert(0) += 1;
    }
    TaskState::ALL
        .iter()
        .filter_map(|state| {
            let count = counts.get(state).copied().unwrap_or(0);
            (count > 0).then(|| format!("{count} {}", state.as_str()))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 'just now' below 60 s, then '5 min ago', '3 h ago' below 48 h, '4 d ago'. For the future: 'in 5 min'.
pub fn ago(at: f64, now: f64) -> String {
    if at > now {
        let seconds = at - now;
        if seconds < 3600.0 {
            return format!("in {} min", (seconds / 60.0).floor() as i64);
        }
        if seconds < 48.0 * 3600.0 {
            return format!("in {} h", (seconds / 3600.0).floor() as i64);
        }
        return format!("in {} d", (seconds / 86400.0).floor() as i64);
    }
    let seconds = now - at;
    if seconds < 60.0 {
        return "just now".to_string();
    }
    if seconds < 3600.0 {
        return format!("{} min ago", (seconds / 60.0).floor() as i64);
    }
    if seconds < 48.0 * 3600.0 {
        return format!("{} h ago", (seconds / 3600.0).floor() as i64);
    }
    format!("{} d ago", (seconds / 86400.0).floor() as i64)
}

fn pull_line(pull: &Pull) -> Vec<Span> {
    let note = if pull.note.is_empty() {
        String::new()
    } else {
        format!(": {}", clean(&pull.note))
    };
    let where_ = if pull.url.is_empty() {
        format!("for {}", clean(&pull.repository))
    } else {
        clean(&pull.url)
    };
    let text = format!(
        "Pull request {} {}{}",
        where_,
        doing(pull.state, pull.number),
        note
    );
    let style = if pull.state == PullState::Person {
        Some(Style::Red)
    } else {
        None
    };
    vec![Span::styled(text, style)]
}

/// One line about a pull request, for a person.
pub fn pull_text(pull: &Pull) -> String {
    pull_line(pull)
        .into_iter()
        .map(|span| span.text)
        .collect()
}

fn build_status(
    db: &Rc<Database>,
    _settings: &Settings,
    job_id: Option<&str>,
) -> Result<Doc, ViewError> {
    let store = TaskStore::new(Rc::clone(db));
    let mut doc = Doc::new();
    if db.flag("kill")?.is_some_and(|value| !value.is_empty()) {
        doc.line(vec![Span::styled("Office is stopped.", Some(Style::Red))]);
    } else if db.flag("paused")?.is_some_and(|value| !value.is_empty()) {
        doc.line(vec![Span::styled("Office is paused.", Some(Style::Yellow))]);
    }
    let jobs = match job_id {
        Some(id) => vec![store.job(id).map_err(ViewError::from)?],
        None => store.jobs().map_err(ViewError::from)?,
    };
    if jobs.is_empty() {
        doc.line(vec![Span::plain("No jobs.")]);
        return Ok(doc);
    }

    let mut table = TableData::new(&["id", "objective", "state", "tasks"]);
    for job in &jobs {
        let tasks = store.tasks(Some(&job.id), &[]).map_err(ViewError::from)?;
        let counts = state_counts(&tasks);
        table.add_row(vec![
            CellText::plain(clean(&job.id)),
            CellText::plain(clean(&job.objective)),
            CellText::plain(job.state.as_str()),
            CellText::plain(if counts.is_empty() { "-".to_string() } else { counts }),
        ]);
    }
    doc.table(table);

    let needs = store.for_person(job_id).map_err(ViewError::from)?;
    if !needs.is_empty() {
        doc.line(vec![Span::plain("Needs a person:")]);
        let mut needs_table = TableData::new(&["id", "state", "reason"]);
        for task in &needs {
            needs_table.add_row(vec![
                CellText::plain(clean(&task.id)),
                state_cell(task.state),
                CellText::plain(clean(&task.reason)),
            ]);
        }
        doc.table(needs_table);
    }
    let shown: HashSet<&str> = jobs.iter().map(|job| job.id.as_str()).collect();
    let over: &[PullState] = if job_id.is_some() { &[] } else { OVER };
    for pull in Pulls::new(Rc::clone(db)).all()? {
        if shown.contains(pull.job_id.as_str()) && !over.contains(&pull.state) {
            doc.lines(vec![pull_line(&pull)]);
        }
    }
    Ok(doc)
}

/// Overview of the office and its jobs.
pub fn status(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
) -> Result<String, ViewError> {
    status_with(db, settings, job_id, &RenderOptions::default())
}

pub fn status_with(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    options: &RenderOptions,
) -> Result<String, ViewError> {
    Ok(build_status(db, settings, job_id)?.render(options))
}

fn collect_tree(items: Vec<Task>) -> Vec<Task> {
    let known: HashSet<String> = items.iter().map(|task| task.id.clone()).collect();
    let mut children: HashMap<String, Vec<Task>> = HashMap::new();
    let mut roots: Vec<Task> = Vec::new();
    for task in items {
        if let Some(parent) = &task.parent_id {
            if known.contains(parent) {
                children.entry(parent.clone()).or_default().push(task);
                continue;
            }
        }
        roots.push(task);
    }
    let mut ordered = Vec::new();
    fn walk(task: Task, children: &HashMap<String, Vec<Task>>, ordered: &mut Vec<Task>) {
        let id = task.id.clone();
        ordered.push(task);
        if let Some(kids) = children.get(&id) {
            for child in kids {
                walk(child.clone(), children, ordered);
            }
        }
    }
    for root in roots {
        walk(root, &children, &mut ordered);
    }
    ordered
}

fn build_tasks(
    db: &Rc<Database>,
    _settings: &Settings,
    job_id: Option<&str>,
    everything: Option<bool>,
) -> Result<Doc, ViewError> {
    let store = TaskStore::new(Rc::clone(db));
    let mut items = store.tasks(job_id, &[]).map_err(ViewError::from)?;
    if !everything.unwrap_or(false) {
        items.retain(|task| {
            !crate::models::INTERNAL.contains(&task.contract.kind)
                && task.state != TaskState::Completed
                && task.state != TaskState::Cancelled
        });
    }
    let mut doc = Doc::new();
    if items.is_empty() {
        doc.line(vec![Span::plain("No tasks.")]);
        return Ok(doc);
    }
    let ordered = collect_tree(items);
    let mut table = TableData::new(&["id", "state", "agent", "tries", "task"]);
    for task in &ordered {
        let objective = first_line(&task.contract.objective);
        let mut what = format!(
            "{}{} ({})",
            "  ".repeat(task.depth.max(0) as usize),
            clean(&objective),
            task.contract.kind
        );
        if !task.reason.is_empty() {
            what.push('\n');
            what.push_str(&clean(&task.reason));
        }
        table.add_row(vec![
            CellText::plain(clean(&task.id)),
            state_cell(task.state),
            CellText::plain(clean(task.agent_id.as_deref().unwrap_or(""))),
            CellText::plain(format!(
                "{}/{}",
                task.attempts, task.contract.budget.max_attempts
            )),
            CellText::plain(what),
        ]);
    }
    doc.table(table);
    Ok(doc)
}

/// A table of tasks.
pub fn tasks(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    everything: Option<bool>,
) -> Result<String, ViewError> {
    tasks_with(db, settings, job_id, everything, &RenderOptions::default())
}

pub fn tasks_with(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    everything: Option<bool>,
    options: &RenderOptions,
) -> Result<String, ViewError> {
    Ok(build_tasks(db, settings, job_id, everything)?.render(options))
}

fn budget_text(budget: &Budget) -> String {
    let option = |value: Option<i64>| match value {
        Some(value) => value.to_string(),
        None => "None".to_string(),
    };
    format!(
        "max_attempts={} turn_timeout={} max_tokens={} max_requests={} junior_messages={} premium_messages={} max_children={}",
        budget.max_attempts,
        budget.turn_timeout,
        option(budget.max_tokens),
        option(budget.max_requests),
        budget.junior_messages,
        budget.premium_messages,
        budget.max_children
    )
}

fn build_task(
    db: &Rc<Database>,
    settings: &Settings,
    task_id: &str,
) -> Result<Doc, ViewError> {
    let store = TaskStore::new(Rc::clone(db));
    let item = store.get(task_id).map_err(ViewError::from)?;
    let contract = &item.contract;
    let mut fields = TableData::new(&["field", "value"]);
    fn add_to(table: &mut TableData, name: &str, value: String) {
        table.add_row(vec![CellText::plain(name), CellText::plain(value)]);
    }
    add_to(&mut fields, "id", clean(&item.id));
    add_to(&mut fields, "job", clean(&item.job_id));
    if let Some(parent) = item.parent_id.as_deref().filter(|value| !value.is_empty()) {
        add_to(&mut fields, "parent", clean(parent));
    }
    fields.add_row(vec![
        CellText::plain("state"),
        state_cell(item.state),
    ]);
    if !item.reason.is_empty() {
        add_to(&mut fields, "reason", clean(&item.reason));
    }
    if let Some(agent) = item.agent_id.as_deref().filter(|value| !value.is_empty()) {
        add_to(&mut fields, "agent", clean(agent));
    }
    add_to(&mut fields, "objective", clean(&contract.objective));
    if !contract.specification.is_empty() {
        add_to(&mut fields, "specification", clean(&contract.specification));
    }
    add_to(&mut fields, "kind", contract.kind.to_string());
    add_to(&mut fields, "role", contract.role.to_string());
    if let Some(agent) = contract.agent.as_deref().filter(|value| !value.is_empty()) {
        add_to(&mut fields, "contract agent", clean(agent));
    }
    if !contract.permitted_paths.is_empty() {
        add_to(
            &mut fields,
            "permitted paths",
            contract
                .permitted_paths
                .iter()
                .map(|path| clean(path))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if !contract.acceptance_paths.is_empty() {
        add_to(
            &mut fields,
            "acceptance paths",
            contract
                .acceptance_paths
                .iter()
                .map(|path| clean(path))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if !contract.validation.is_empty() {
        let lines: Vec<String> = contract
            .validation
            .iter()
            .map(|command| {
                let mut line = clean(&command.run);
                if let Some(pattern) = command.must_match.as_deref().filter(|value| !value.is_empty()) {
                    line.push_str(&format!(" (must match {})", clean(pattern)));
                }
                line
            })
            .collect();
        add_to(&mut fields, "validation", lines.join("\n"));
    }
    if !contract.acceptance_criteria.is_empty() {
        add_to(
            &mut fields,
            "acceptance criteria",
            contract
                .acceptance_criteria
                .iter()
                .map(|item| clean(item))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if !contract.required_artifacts.is_empty() {
        add_to(
            &mut fields,
            "required artifacts",
            contract
                .required_artifacts
                .iter()
                .map(|path| clean(path))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    add_to(&mut fields, "complexity", contract.complexity.to_string());
    add_to(&mut fields, "risk", contract.risk.to_string());
    add_to(&mut fields, "data policy", contract.data_policy.to_string());
    if let Some(deadline) = contract.deadline {
        add_to(&mut fields, "deadline", ago(deadline, now()));
    }
    if contract.budget != Budget::default() {
        add_to(&mut fields, "budget", budget_text(&contract.budget));
    }
    add_to(&mut fields, "commit", clean(item.commit.as_deref().unwrap_or("-")));
    add_to(
        &mut fields,
        "artifacts",
        clean(
            &settings
                .artifacts()
                .join(&item.job_id)
                .join(&item.id)
                .display()
                .to_string(),
        ),
    );
    let mut doc = Doc::new();
    doc.table(fields);

    let deps = store.dependencies(&item.id).map_err(ViewError::from)?;
    doc.line(vec![Span::plain("Dependencies:")]);
    if deps.is_empty() {
        doc.line(vec![Span::plain("none")]);
    } else {
        let mut dep_table = TableData::new(&["id", "state", "objective"]);
        for dep in &deps {
            dep_table.add_row(vec![
                CellText::plain(clean(&dep.id)),
                state_cell(dep.state),
                CellText::plain(clean(&dep.contract.objective)),
            ]);
        }
        doc.table(dep_table);
    }

    let rows = db.all(
        "SELECT * FROM attempts WHERE task_id = ? ORDER BY number",
        &[&item.id],
    )?;
    doc.line(vec![Span::plain("Attempts:")]);
    if rows.is_empty() {
        doc.line(vec![Span::plain("none")]);
    } else {
        let mut attempts = TableData::new(&[
            "number", "agent", "outcome", "duration", "tokens", "detail",
        ]);
        for row in &rows {
            let number: i64 = row.get("number");
            let agent: String = row.get("agent_id");
            let outcome: Option<String> = row.get("outcome");
            let started: f64 = row.get("started_at");
            let ended: Option<f64> = row.get("ended_at");
            let duration = match ended {
                Some(ended) => format!("{:.1} s", (ended - started).max(0.0)),
                None => "running".to_string(),
            };
            let input: Option<i64> = row.get("input_tokens");
            let output: Option<i64> = row.get("output_tokens");
            let tokens = input.unwrap_or(0) + output.unwrap_or(0);
            let detail: String = row.get("detail");
            attempts.add_row(vec![
                CellText::plain(number.to_string()),
                CellText::plain(clean(&agent)),
                CellText::plain(clean(outcome.as_deref().unwrap_or("running"))),
                CellText::plain(duration),
                CellText::plain(compat::thousands(tokens)),
                CellText::plain(clean(&detail)),
            ]);
        }
        doc.table(attempts);
    }

    let report = store.last_validation(&item.id).map_err(ViewError::from)?;
    doc.line(vec![Span::plain("Last validation:")]);
    match report {
        Some(report) => {
            let summary = clean(&report.summary(None));
            let lines: Vec<Vec<Span>> = summary
                .split('\n')
                .map(|line| vec![Span::plain(line.to_string())])
                .collect();
            doc.lines(lines);
        }
        None => doc.line(vec![Span::plain("none")]),
    }
    Ok(doc)
}

/// Everything about one task.
pub fn task(
    db: &Rc<Database>,
    settings: &Settings,
    task_id: &str,
) -> Result<String, ViewError> {
    task_with(db, settings, task_id, &RenderOptions::default())
}

pub fn task_with(
    db: &Rc<Database>,
    settings: &Settings,
    task_id: &str,
    options: &RenderOptions,
) -> Result<String, ViewError> {
    Ok(build_task(db, settings, task_id)?.render(options))
}

fn build_agents(db: &Rc<Database>, settings: &Settings) -> Result<Doc, ViewError> {
    let mut doc = Doc::new();
    if settings.agents.is_empty() {
        doc.line(vec![Span::plain("No agents.")]);
        return Ok(doc);
    }
    let store = TaskStore::new(Rc::clone(db));
    let running: HashMap<String, String> = store
        .tasks(None, &[TaskState::Running])
        .map_err(ViewError::from)?
        .into_iter()
        .filter_map(|task| task.agent_id.map(|agent| (agent, task.id)))
        .collect();
    let mut unread: HashMap<String, i64> = HashMap::new();
    for row in db.all(
        "SELECT recipient, count(*) FROM messages WHERE read_at IS NULL GROUP BY recipient",
        &[],
    )? {
        let recipient: String = row.get(0);
        let count: i64 = row.get(1);
        unread.insert(recipient, count);
    }
    let mut table = TableData::new(&["id", "role", "provider", "model", "kind", "now", "unread"]);
    for agent in settings.agents.values() {
        table.add_row(vec![
            CellText::plain(clean(&agent.id)),
            CellText::plain(agent.role.to_string()),
            CellText::plain(clean(&agent.provider)),
            CellText::plain(clean(&agent.model)),
            CellText::plain(if agent.elastic { "elastic" } else { "core" }),
            CellText::plain(clean(running.get(&agent.id).map(String::as_str).unwrap_or("free"))),
            CellText::plain(unread.get(&agent.id).copied().unwrap_or(0).to_string()),
        ]);
    }
    doc.table(table);
    Ok(doc)
}

/// A table of all configured agents.
pub fn agents(db: &Rc<Database>, settings: &Settings) -> Result<String, ViewError> {
    agents_with(db, settings, &RenderOptions::default())
}

pub fn agents_with(
    db: &Rc<Database>,
    settings: &Settings,
    options: &RenderOptions,
) -> Result<String, ViewError> {
    Ok(build_agents(db, settings)?.render(options))
}

fn build_messages(
    db: &Rc<Database>,
    _settings: &Settings,
    job_id: Option<&str>,
    limit: Option<i64>,
) -> Result<Doc, ViewError> {
    let mut doc = Doc::new();
    let limit = limit.unwrap_or(30);
    if limit <= 0 {
        doc.line(vec![Span::plain("No messages.")]);
        return Ok(doc);
    }
    let filter: Option<&str> = job_id.filter(|value| !value.is_empty());
    let rows = db.all(
        "SELECT * FROM messages WHERE (? IS NULL OR job_id = ?) ORDER BY created_at DESC, id DESC LIMIT ?",
        &[&filter, &filter, &limit],
    )?;
    if rows.is_empty() {
        doc.line(vec![Span::plain("No messages.")]);
        return Ok(doc);
    }
    let mut lines: Vec<Vec<Span>> = Vec::new();
    for row in rows.iter().rev() {
        let sender: String = row.get("sender");
        let recipient: String = row.get("recipient");
        let kind: String = row.get("type");
        let body: String = row.get("body");
        let id: String = row.get("id");
        let task_id: Option<String> = row.get("task_id");
        let created_at: f64 = row.get("created_at");
        let read_at: Option<f64> = row.get("read_at");
        let unread = if read_at.is_some() { "" } else { ", unread" };
        lines.push(vec![
            Span::styled(
                format!(
                    "{} -> {}: {}",
                    clean(&sender),
                    clean(&recipient),
                    clean(&kind)
                ),
                Some(Style::Bold),
            ),
            Span::styled(
                format!(
                    "  {}{}",
                    ago(created_at, now()),
                    unread
                ),
                Some(Style::Dim),
            ),
        ]);
        lines.push(vec![Span::styled(
            format!(
                "{} about {}",
                clean(&id),
                clean(task_id.as_deref().unwrap_or("None"))
            ),
            Some(Style::Dim),
        )]);
        for body_line in clean(&body).split('\n') {
            lines.push(vec![Span::plain(body_line)]);
        }
        lines.push(Vec::new());
    }
    // Python's `out.rstrip()` removes the final blank lines.
    while lines.last().is_some_and(|line| {
        line.iter().all(|span| span.text.trim().is_empty())
    }) {
        lines.pop();
    }
    doc.lines(lines);
    Ok(doc)
}

/// The last `limit` messages, oldest first.
pub fn messages(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    limit: Option<i64>,
) -> Result<String, ViewError> {
    messages_with(db, settings, job_id, limit, &RenderOptions::default())
}

pub fn messages_with(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    limit: Option<i64>,
    options: &RenderOptions,
) -> Result<String, ViewError> {
    Ok(build_messages(db, settings, job_id, limit)?.render(options))
}

fn build_decisions(
    db: &Rc<Database>,
    _settings: &Settings,
    job_id: Option<&str>,
) -> Result<Doc, ViewError> {
    let mut doc = Doc::new();
    let filter: Option<&str> = job_id.filter(|value| !value.is_empty());
    let rows = db.all(
        "SELECT * FROM decisions WHERE (? IS NULL OR job_id = ?) ORDER BY created_at, id",
        &[&filter, &filter],
    )?;
    if rows.is_empty() {
        doc.line(vec![Span::plain("No decisions.")]);
        return Ok(doc);
    }
    let superseded: HashSet<String> = rows
        .iter()
        .filter_map(|row| row.get::<Option<String>>("supersedes"))
        .collect();
    let mut table = TableData::new(&["id", "author", "title", "body", "status"]);
    for row in &rows {
        let id: String = row.get("id");
        let author: String = row.get("author");
        let title: String = row.get("title");
        let body: String = row.get("body");
        table.add_row(vec![
            CellText::plain(clean(&id)),
            CellText::plain(clean(&author)),
            CellText::plain(clean(&title)),
            CellText::plain(clean(&body)),
            CellText::plain(if superseded.contains(&id) { "superseded" } else { "" }),
        ]);
    }
    doc.table(table);
    Ok(doc)
}

/// All decisions, oldest first.
pub fn decisions(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
) -> Result<String, ViewError> {
    decisions_with(db, settings, job_id, &RenderOptions::default())
}

pub fn decisions_with(
    db: &Rc<Database>,
    settings: &Settings,
    job_id: Option<&str>,
    options: &RenderOptions,
) -> Result<String, ViewError> {
    Ok(build_decisions(db, settings, job_id)?.render(options))
}

fn two_numbers(row: &Option<Row>) -> (i64, i64) {
    match row {
        Some(row) => (row.get(0), row.get(1)),
        None => (0, 0),
    }
}

fn build_quota(db: &Rc<Database>, settings: &Settings) -> Result<Doc, ViewError> {
    let mut doc = Doc::new();
    if settings.providers.is_empty() {
        doc.line(vec![Span::plain("No providers.")]);
        return Ok(doc);
    }
    let providers = Providers::new(Rc::clone(db));
    let at = now();
    let cutoff = at - 86400.0;
    let mut notes: Vec<Vec<Span>> = Vec::new();
    let mut table = TableData::new(&["provider", "state", "last 24 h", "in total", "remaining"]);
    for (name, config) in settings.providers.iter() {
        let provider_status = providers.status(name)?;
        let mut label = if provider_status.paused {
            "paused".to_string()
        } else if provider_status.down_until > at {
            "waiting".to_string()
        } else {
            "available".to_string()
        };
        if provider_status.down_until > at {
            let certainty = if provider_status.reset_known { "known" } else { "guess" };
            label.push_str(&format!(
                "\nnext {} ({certainty})",
                ago(provider_status.down_until, at)
            ));
        }
        let recent = db.one(
            "SELECT coalesce(sum(requests), 0), coalesce(sum(input_tokens + output_tokens), 0) FROM attempts WHERE provider = ? AND started_at >= ?",
            &[&name, &cutoff],
        )?;
        let total = db.one(
            "SELECT coalesce(sum(requests), 0), coalesce(sum(input_tokens + output_tokens), 0) FROM attempts WHERE provider = ?",
            &[&name],
        )?;
        let known = Allowances::new(Rc::clone(db)).known(name)?;
        let left = known
            .iter()
            .map(|allowance| {
                let mut text = clean(&allowance.left());
                if let Some(resets_at) = allowance.resets_at.filter(|value| *value != 0.0) {
                    text.push_str(&format!(", resets {}", ago(resets_at, at)));
                }
                text
            })
            .collect::<Vec<_>>()
            .join("\n");
        let (recent_requests, recent_tokens) = two_numbers(&recent);
        let (total_requests, total_tokens) = two_numbers(&total);
        let state_style = if label == "available" { None } else { Some(Style::Yellow) };
        table.add_row(vec![
            CellText::plain(format!(
                "{}\n({})",
                clean(name),
                clean(&config.reach.to_string())
            )),
            CellText::styled(clean(&label), state_style),
            CellText::plain(format!(
                "{} requests\n{} tokens",
                compat::thousands(recent_requests),
                compat::thousands(recent_tokens)
            )),
            CellText::plain(format!(
                "{} requests\n{} tokens",
                compat::thousands(total_requests),
                compat::thousands(total_tokens)
            )),
            CellText::plain(if left.is_empty() { "unknown".to_string() } else { left }),
        ]);
        if !provider_status.detail.is_empty() {
            notes.push(vec![Span::plain(format!(
                "{}: {}",
                clean(name),
                clean(&provider_status.detail)
            ))]);
        }
    }
    doc.table(table);
    if !notes.is_empty() {
        doc.lines(notes);
    }
    Ok(doc)
}

/// One row per configured provider.
pub fn quota(db: &Rc<Database>, settings: &Settings) -> Result<String, ViewError> {
    quota_with(db, settings, &RenderOptions::default())
}

pub fn quota_with(
    db: &Rc<Database>,
    settings: &Settings,
    options: &RenderOptions,
) -> Result<String, ViewError> {
    Ok(build_quota(db, settings)?.render(options))
}
