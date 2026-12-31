//! Python module: `cli/office.py`.
//!
//! The office in the terminal, for `ai-council office`. The screen is built as text with plain ANSI escape
//! sequences; it never depends on a terminal to be built, and tests can render it into a string.

use std::cmp::Ordering;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};
use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};
use unicode_width::UnicodeWidthChar;

use crate::cli::views::ago;
use crate::compat;
use crate::config::Settings;
use crate::db::Database;
use crate::models::{JobState, TaskState, now};
use crate::orchestrator::office::is_open;
use crate::web::data::{self, DataError};
use crate::web::model::State;

pub const NEEDS_PERSON: &[TaskState] = &[TaskState::NeedsHelp, TaskState::NeedsApproval];
pub const OVER: &[JobState] = &[JobState::Finished, JobState::Cancelled];

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error(transparent)]
    Data(#[from] DataError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("interrupted")]
    Interrupted,
}

/// Colour and width used when rendering the office screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenOptions {
    pub width: usize,
    pub colors: bool,
}

impl Default for ScreenOptions {
    fn default() -> Self {
        Self {
            width: 100,
            colors: false,
        }
    }
}

/// Options for `watch`. `terminal` tells whether somebody looks at a terminal; colours are only used on a
/// terminal and never when `NO_COLOR` is set.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchOptions {
    pub seconds: f64,
    pub width: usize,
    pub height: usize,
    pub terminal: bool,
    pub colors: bool,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            seconds: 1.0,
            width: 80,
            height: 24,
            terminal: false,
            colors: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Bold,
    Dim,
    Red,
    Yellow,
    Green,
}

impl Style {
    fn code(self) -> &'static str {
        match self {
            Style::Bold => "1",
            Style::Dim => "2",
            Style::Red => "31",
            Style::Yellow => "33",
            Style::Green => "32",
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
struct Row {
    spans: Vec<Span>,
}

impl Row {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            spans: vec![Span::plain(text)],
        }
    }

    fn styled(text: impl Into<String>, style: Option<Style>) -> Self {
        Self {
            spans: vec![Span::styled(text, style)],
        }
    }

    fn append(&mut self, text: impl Into<String>) {
        self.spans.push(Span::plain(text));
    }
}

/// Characters that are not printable become spaces.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|ch| if compat::is_printable(ch) { ch } else { ' ' })
        .collect()
}

fn first_line(text: &str) -> &str {
    text.split_once('\n').map_or(text, |(first, _)| first)
}

fn local_time(when: f64) -> String {
    Local
        .timestamp_opt(when.floor() as i64, 0)
        .single()
        .map(|moment| moment.format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".to_string())
}

struct Part {
    heading: String,
    rows: Vec<Row>,
    tail: bool,
    over: usize,
    shown: usize,
}

impl Part {
    fn new(heading: &str, rows: Vec<Row>, tail: bool, over: usize) -> Self {
        let shown = rows.len();
        Self {
            heading: heading.to_string(),
            rows,
            tail,
            over,
            shown,
        }
    }
}

fn office(state: &State) -> Row {
    let style = match state.office.state.as_str() {
        "open" => Some(Style::Green),
        "paused" => Some(Style::Yellow),
        _ => Some(Style::Red),
    };
    let working = state
        .workers
        .iter()
        .filter(|worker| worker.task_id.is_some())
        .count();
    let pressure = match state.office.pressure.as_deref() {
        Some(text) if !text.is_empty() => format!("  {}", clean(text)),
        _ => String::new(),
    };
    Row {
        spans: vec![
            Span::plain("The office is "),
            Span::styled(clean(&state.office.state), style),
            Span::plain(format!("  {working} at work")),
            Span::plain(pressure),
        ],
    }
}

fn jobs(state: &State) -> (Vec<Row>, usize) {
    let active: Vec<_> = state
        .jobs
        .iter()
        .filter(|job| !OVER.contains(&job.state))
        .collect();
    let over: Vec<_> = state
        .jobs
        .iter()
        .filter(|job| OVER.contains(&job.state))
        .collect();
    let active_count = active.len();
    let mut rows = Vec::new();
    for job in active.into_iter().chain(over) {
        let objective = clean(first_line(&job.objective));
        let fields = [
            clean(&job.id),
            clean(&job.project),
            objective,
            clean(job.state.as_str()),
            format!("{}/{}", job.done, job.total),
        ];
        let text = fields.join("  ");
        rows.push(Row::plain(format!(
            "{text}  {}",
            ago(job.created_at, state.now)
        )));
    }
    (rows, active_count)
}

fn pulls(state: &State) -> Vec<Row> {
    let mut rows = Vec::new();
    for pull in &state.pulls {
        if pull.over {
            continue;
        }
        let number = match pull.number {
            Some(number) => format!("#{number} "),
            None => String::new(),
        };
        let style = if pull.needs_person {
            Some(Style::Yellow)
        } else {
            None
        };
        let title = clean(first_line(&pull.title));
        rows.push(Row::styled(
            format!("{number}{title}  {}", clean(&pull.doing)),
            style,
        ));
    }
    rows
}

fn work(state: &State) -> Vec<Row> {
    let mut titles = std::collections::HashMap::new();
    for task in &state.tasks {
        titles.insert(task.id.as_str(), task.title.as_str());
    }
    let mut rows = Vec::new();
    for worker in &state.workers {
        let Some(task_id) = worker.task_id.as_deref() else {
            continue;
        };
        let title = clean(first_line(titles.get(task_id).copied().unwrap_or(task_id)));
        let elapsed = match worker.since {
            Some(since) => ago(since, state.now),
            None => String::new(),
        };
        let left = format!("{}  {title}  {elapsed}", clean(&worker.id));
        let plural = if worker.requests != 1 { "s" } else { "" };
        rows.push(Row::plain(format!(
            "{left}  {} request{plural}, {} tokens",
            worker.requests, worker.tokens
        )));
    }
    rows
}

fn waiting(state: &State) -> Vec<Row> {
    let mut rows = Vec::new();
    for task in &state.tasks {
        if NEEDS_PERSON.contains(&task.state) && !task.helped {
            let reason = if task.reason.is_empty() {
                String::new()
            } else {
                format!("  {}", clean(&task.reason))
            };
            rows.push(Row::styled(
                format!("{}  {}{reason}", clean(&task.id), clean(&task.title)),
                Some(Style::Yellow),
            ));
        }
    }
    rows
}

fn providers(state: &State) -> Vec<Row> {
    let mut rows = Vec::new();
    for provider in &state.providers {
        let load = match provider.limit {
            Some(limit) => format!("{}/{limit}", provider.in_flight),
            None => provider.in_flight.to_string(),
        };
        let tone = if provider.state == "available" {
            None
        } else {
            Some(Style::Yellow)
        };
        let mut row = Row {
            spans: vec![
                Span::plain(clean(&provider.name)),
                Span::plain("  "),
                Span::styled(clean(&provider.state), tone),
            ],
        };
        row.append(format!("  {load}"));
        if let Some(speed) = provider.speed {
            row.append(format!("  {:.0} tokens/s", compat::round_half_even(speed)));
        }
        if !provider.left.is_empty() {
            let left = provider
                .left
                .iter()
                .map(|item| clean(item))
                .collect::<Vec<_>>()
                .join("; ");
            row.append(format!("  {left}"));
        }
        rows.push(row);
    }
    rows
}

fn messages(state: &State) -> Vec<Row> {
    let mut sorted: Vec<_> = state.messages.iter().collect();
    sorted.sort_by(|a, b| a.at.partial_cmp(&b.at).unwrap_or(Ordering::Equal));
    let mut rows = Vec::new();
    for message in sorted {
        let when = local_time(message.at);
        let who = format!(
            "{} -> {}",
            clean(&message.sender),
            clean(&message.recipient)
        );
        let body = clean(first_line(&message.body));
        rows.push(Row::plain(format!("{when}  {who}  {body}")));
    }
    rows
}

fn events(state: &State) -> Vec<Row> {
    let mut sorted: Vec<_> = state.events.iter().collect();
    sorted.sort_by_key(|event| event.seq);
    let mut rows = Vec::new();
    for event in sorted {
        let style = match event.level.as_str() {
            "bad" => Some(Style::Red),
            "good" => Some(Style::Green),
            _ => None,
        };
        rows.push(Row {
            spans: vec![
                Span::plain(format!("{}  ", local_time(event.at))),
                Span::styled(clean(&event.text), style),
            ],
        });
    }
    rows
}

fn cost(parts: &[Part]) -> usize {
    1 + parts
        .iter()
        .map(|part| {
            if part.shown == 0 {
                0
            } else if part.shown == part.rows.len() {
                part.shown + 1
            } else {
                part.shown + 2
            }
        })
        .sum::<usize>()
}

/// Shorten messages and events, then finished jobs, then the rest from below.
fn fit(parts: &mut [Part], height: i64) {
    let height = height.max(0) as usize;
    let tail: Vec<usize> = parts
        .iter()
        .enumerate()
        .filter(|(_, part)| part.tail)
        .map(|(index, _)| index)
        .collect();
    while cost(parts) > height && tail.iter().any(|&index| parts[index].shown > 0) {
        for &index in &tail {
            if cost(parts) <= height {
                break;
            }
            parts[index].shown = parts[index].shown.saturating_sub(1);
        }
    }
    for index in 0..parts.len() {
        if parts[index].over > 0 {
            let floor = parts[index].rows.len() - parts[index].over;
            while parts[index].shown > floor && cost(parts) > height {
                parts[index].shown -= 1;
            }
        }
    }
    for index in (0..parts.len()).rev() {
        while parts[index].shown > 0 && cost(parts) > height {
            parts[index].shown -= 1;
        }
    }
}

fn spans_to_chars(spans: &[Span]) -> Vec<(char, Option<Style>)> {
    let mut chars = Vec::new();
    for span in spans {
        for ch in span.text.chars() {
            let ch = if compat::is_printable(ch) { ch } else { ' ' };
            chars.push((ch, span.style));
        }
    }
    chars
}

fn render_row(row: &Row, width: usize, colors: bool) -> String {
    let chars = spans_to_chars(&row.spans);
    let total_width: usize = chars
        .iter()
        .map(|(ch, _)| ch.width().unwrap_or(0))
        .sum();
    let (kept, ellipsis) = if total_width <= width {
        (chars.as_slice(), false)
    } else if width == 0 {
        (&chars[..0], false)
    } else {
        let limit = width - 1;
        let mut used = 0usize;
        let mut end = 0usize;
        for (index, (ch, _)) in chars.iter().enumerate() {
            let w = ch.width().unwrap_or(0);
            if used + w > limit {
                break;
            }
            used += w;
            end = index + 1;
        }
        (&chars[..end], true)
    };
    let mut out = String::new();
    let mut index = 0;
    while index < kept.len() {
        let style = kept[index].1;
        let mut text = String::new();
        while index < kept.len() && kept[index].1 == style {
            text.push(kept[index].0);
            index += 1;
        }
        if colors {
            if let Some(style) = style {
                if !text.is_empty() {
                    out.push_str(&format!("\x1b[{}m{text}\x1b[0m", style.code()));
                    continue;
                }
            }
        }
        out.push_str(&text);
    }
    if ellipsis && colors {
        if let Some(style) = kept.last().and_then(|(_, style)| *style) {
            out.push_str(&format!("\x1b[{}m…\x1b[0m", style.code()));
            return out;
        }
    }
    if ellipsis {
        out.push('…');
    }
    out
}

/// The whole office on one screen of `height` lines, never higher.
pub fn screen(state: &State, height: i64) -> String {
    screen_with(state, height, &ScreenOptions::default())
}

pub fn screen_with(state: &State, height: i64, options: &ScreenOptions) -> String {
    if height <= 0 {
        return String::new();
    }
    let job_rows = jobs(state);
    let active = job_rows.1;
    let jobs_part = Part::new("Jobs", job_rows.0, false, 0);
    let over_jobs = jobs_part.rows.len().saturating_sub(active);
    let mut parts = vec![
        Part::new("Jobs", jobs_part.rows, false, over_jobs),
        Part::new("Pull requests", pulls(state), false, 0),
        Part::new("At work", work(state), false, 0),
        Part::new("Needs a person", waiting(state), false, 0),
        Part::new("Providers", providers(state), false, 0),
        Part::new("Messages", messages(state), true, 0),
        Part::new("Events", events(state), true, 0),
    ];
    parts.retain(|part| !part.rows.is_empty());
    fit(&mut parts, height);
    let colors = options.colors && std::env::var_os("NO_COLOR").is_none();
    let width = options.width.max(1);
    let mut lines = vec![render_row(&office(state), width, colors)];
    for part in &parts {
        if part.shown == 0 {
            continue;
        }
        lines.push(render_row(
            &Row::styled(part.heading.clone(), Some(Style::Bold)),
            width,
            colors,
        ));
        let missing = part.rows.len() - part.shown;
        let marker = if missing > 0 {
            vec![Row::styled(format!("... {missing} more"), Some(Style::Dim))]
        } else {
            Vec::new()
        };
        if part.tail {
            let start = part.rows.len() - part.shown;
            lines.extend(marker.iter().map(|row| render_row(row, width, colors)));
            lines.extend(
                part.rows[start..]
                    .iter()
                    .map(|row| render_row(row, width, colors)),
            );
        } else {
            lines.extend(
                part.rows[..part.shown]
                    .iter()
                    .map(|row| render_row(row, width, colors)),
            );
            lines.extend(marker.iter().map(|row| render_row(row, width, colors)));
        }
    }
    lines.join("\n")
}

pub fn screen_to(
    state: &State,
    height: i64,
    options: &ScreenOptions,
    out: &mut dyn Write,
) -> io::Result<()> {
    out.write_all(screen_with(state, height, options).as_bytes())
}

fn current(
    db: &std::rc::Rc<Database>,
    settings: &Settings,
    height: i64,
    options: &ScreenOptions,
) -> Result<String, WatchError> {
    let state = data::state(db, settings, is_open(settings), now())?;
    Ok(screen_with(&state, height, options))
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_signal: i32) {
    INTERRUPTED.store(true, AtomicOrdering::SeqCst);
}

/// Shows the office until the person presses Ctrl-C, or once if nobody looks at a terminal.
///
/// On a terminal Ctrl-C is caught so that the alternate screen and the cursor are restored before returning.
pub fn watch(
    db: &std::rc::Rc<Database>,
    settings: &Settings,
    out: &mut dyn Write,
    options: &WatchOptions,
) -> Result<(), WatchError> {
    let fallback_width = options.width;
    let fallback_height = options.height;
    let mut size = || terminal_size(fallback_width, fallback_height);
    if !options.terminal {
        return watch_with_size(db, settings, out, options, &mut |_seconds| Ok(()), &mut size);
    }
    INTERRUPTED.store(false, AtomicOrdering::SeqCst);
    let action = SigAction::new(
        SigHandler::Handler(on_interrupt),
        SaFlags::empty(),
        SigSet::empty(),
    );
    let previous = unsafe { sigaction(Signal::SIGINT, &action) }
        .map_err(|error| io::Error::from_raw_os_error(error as i32))?;
    let result = watch_with_size(
        db,
        settings,
        out,
        options,
        &mut |seconds| {
            let deadline = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
            loop {
                if INTERRUPTED.load(AtomicOrdering::SeqCst) {
                    return Err(WatchError::Interrupted);
                }
                let now = Instant::now();
                if now >= deadline {
                    return Ok(());
                }
                thread::sleep((deadline - now).min(Duration::from_millis(50)));
            }
        },
        &mut size,
    );
    unsafe {
        let _ = sigaction(Signal::SIGINT, &previous);
    }
    result
}

fn terminal_winsize() -> Option<(usize, usize)> {
    let mut size: nix::libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe {
        nix::libc::ioctl(
            nix::libc::STDOUT_FILENO,
            nix::libc::TIOCGWINSZ,
            &mut size,
        )
    };
    if result == 0 && size.ws_col > 0 && size.ws_row > 0 {
        Some((size.ws_col as usize, size.ws_row as usize))
    } else {
        None
    }
}

/// The terminal size, preferring `COLUMNS`/`LINES` like Python's `shutil.get_terminal_size`, then the terminal
/// itself, then the given fallback.
pub fn terminal_size(fallback_width: usize, fallback_height: usize) -> (usize, usize) {
    let env_number = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|value| *value > 0)
    };
    let columns = env_number("COLUMNS");
    let lines = env_number("LINES");
    if let (Some(columns), Some(lines)) = (columns, lines) {
        return (columns, lines);
    }
    let measured = if columns.is_none() || lines.is_none() {
        terminal_winsize()
    } else {
        None
    };
    let width = columns
        .or_else(|| measured.map(|(width, _)| width))
        .unwrap_or(fallback_width);
    let height = lines
        .or_else(|| measured.map(|(_, height)| height))
        .unwrap_or(fallback_height);
    (width, height)
}

pub fn watch_with_sleep(
    db: &std::rc::Rc<Database>,
    settings: &Settings,
    out: &mut dyn Write,
    options: &WatchOptions,
    sleep: &mut dyn FnMut(f64) -> Result<(), WatchError>,
) -> Result<(), WatchError> {
    let width = options.width;
    let height = options.height;
    let mut size = || (width, height);
    watch_with_size(db, settings, out, options, sleep, &mut size)
}

pub fn watch_with_size(
    db: &std::rc::Rc<Database>,
    settings: &Settings,
    out: &mut dyn Write,
    options: &WatchOptions,
    sleep: &mut dyn FnMut(f64) -> Result<(), WatchError>,
    size: &mut dyn FnMut() -> (usize, usize),
) -> Result<(), WatchError> {
    let colors = options.colors
        && options.terminal
        && std::env::var_os("NO_COLOR").is_none();
    if !options.terminal {
        let (width, _height) = size();
        let screen_options = ScreenOptions {
            width,
            colors: false,
        };
        let text = current(db, settings, 10_000, &screen_options)?;
        out.write_all(text.as_bytes())?;
        out.write_all(b"\n")?;
        return Ok(());
    }
    out.write_all(b"\x1b[?1049h\x1b[?25l")?;
    let result = (|| -> Result<(), WatchError> {
        let (width, height) = size();
        let screen_options = ScreenOptions { width, colors };
        let first = current(db, settings, height as i64, &screen_options)?;
        out.write_all(first.as_bytes())?;
        out.flush()?;
        loop {
            sleep(options.seconds)?;
            let (width, height) = size();
            let screen_options = ScreenOptions { width, colors };
            let frame = current(db, settings, height as i64, &screen_options)?;
            out.write_all(b"\x1b[H\x1b[2J")?;
            out.write_all(frame.as_bytes())?;
            out.flush()?;
        }
    })();
    let _ = out.write_all(b"\x1b[?25h\x1b[?1049l");
    let _ = out.flush();
    result
}
