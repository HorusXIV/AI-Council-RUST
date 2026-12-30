//! Python module: `report.py`.
//!
//! The morning report: what happened since a point in time, what waits, and what only the person can do. It is counted
//! and quoted from the database; no model writes any of it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};

use crate::config::{OrderedMap, Settings};
use crate::conventions::first_line;
use crate::db::{Database, DbError};
use crate::metrics::{CHANGE_KINDS, JobMetrics, MetricsError, Use, job_metrics};
use crate::models::{ALONE, JobState, Pull, PullState, TaskState};
use crate::orchestrator::pull_requests::{PullError, Pulls, doing};
use crate::orchestrator::store::{StoreError, TaskStore};

/// Something that goes on only when the person does something.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Need {
    pub what: String,
    pub how: String, // the command to type, or the address of a pull request
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub title: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobPart {
    pub metrics: JobMetrics,
    pub result: String, // what became of the work as a whole
    pub completed: Vec<Line>,
    pub failed: Vec<Line>,
    pub parked: Vec<Line>,
    pub decisions: Vec<Line>,
    #[serde(default)]
    pub alone: Vec<Line>, // what the office decided or repaired without the person
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub since: f64,
    pub at: f64,
    pub needs: Vec<Need>,
    pub jobs: Vec<JobPart>,
    pub providers: Vec<Line>, // those that cannot be used now
    pub used: OrderedMap<Use>, // by provider, by attempts that started since then
}

#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Metrics(#[from] MetricsError),
    #[error(transparent)]
    Pull(#[from] PullError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Every text that comes from a person or an agent goes through `conventions.first_line`, which leaves one line
/// without keys and control characters. An empty text stays empty. Times in notes are local, "%H:%M", or "%a %H:%M" if
/// more than 20 hours after `at`.
///
/// needs, in this order, whenever it happened, and within each kind the oldest task or job first:
/// - flag "kill": "the office is stopped", else flag "paused": "the office is paused"; both `ai-council resume`
/// - tasks in NEEDS_APPROVAL, then in NEEDS_HELP, but only those in `TaskStore.for_person`:
///   "“<objective>”: <reason>", with `ai-council approve <id>` and `ai-council retry <id>`
/// - pull requests in the state "person": "pull request <number>: <note>" with its url, or if there is no number yet
///   "the pull request of “<objective of the job>”: <note>" with `ai-council deliver <job>`
/// - jobs in the state FINISHED with at least one completed change (kinds implement, test, document), without a pull
///   request and without an event `job.delivered`: "“<objective>” is ready" with `ai-council deliver <job>`
/// - paused providers: "<name> is paused: <detail>" (without ": " if there is no detail), `ai-council resume <name>`
///
/// jobs: those with an event at or after `since`, and those that have not ended (ACTIVE, PAUSED); oldest first.
/// - completed: tasks of the kinds implement, test, document and research in the state COMPLETED, changed at or after
///   `since` (`updated_at`), in the order of `updated_at`; the note is the agent.
/// - failed: the same kinds in the state FAILED, changed at or after `since`; the note is the reason.
/// - parked: tasks of any kind in WAITING_QUOTA; the note is the reason, and if `not_before` is after `at`
///   ", goes on at <time>".
/// - decisions: made at or after `since` and not superseded by another one; the title and the body.
/// - alone: events of the kinds ALONE at or after `since`, oldest first; the title is the objective of the task, the
///   note `text` in the data of the event.
/// - result: with a pull request "pull request <number> <doing(state, number)>" (orchestrator/pull_requests.py), or
///   "the pull request <doing>" without a number; else after `job.delivered` "delivered as <branch of the last one>";
///   else for FINISHED "ready to be delivered" or "nothing was changed"; for CANCELLED "cancelled"; for PAUSED
///   "paused"; else "in progress".
///
/// providers: paused ones "paused", others with `down_until` after `at` "not available until <time>"; if there is a
/// detail, ": <detail>" is added. By name.
pub fn collect(
    db: &Rc<Database>,
    settings: &Settings,
    since: f64,
    at: f64,
) -> Result<Report, ReportError> {
    let needs = _needs(db, at)?;
    let jobs = _jobs(db, settings, since, at)?;
    let providers = _providers(db, at)?;
    let used = _used(db, since)?;
    Ok(Report {
        since,
        at,
        needs,
        jobs,
        providers,
        used,
    })
}

/// The report as Markdown that is also easy to read in a terminal. `test_how_it_looks` in tests/unit/test_report.py
/// shows a whole one. Parts without content are left out, except "Needs you", which then says "Nothing."
///
/// - A need is "- <what>: `<how>`" for a command, and without backquotes for an address.
/// - Under the objective of a job: "<id>, <result>", then ", <completed> of <changes> changes completed" if there are
///   changes, then " in <time>" if the job has ended, else ", for <time> so far". Without changes, a job that has ended
///   gets ", after <time>".
/// - Times: "45 min", "2 h 30 min", "2 h"; rounded to minutes, at least one.
/// - `alone` stands under the heading "Without you:", after the decisions.
/// - A line of a job is "- <title> (<note>)" for completed ones, else "- <title>: <note>", without an empty note.
/// - Numbers have commas for thousands, and "turn" and "request" are singular for 1.
pub fn markdown(report: &Report) -> String {
    let mut blocks = vec![
        format!(
            "# AI-Council, {} to {}",
            _stamp(report.since),
            _stamp(report.at)
        ),
        _needs_section(&report.needs),
    ];
    for part in &report.jobs {
        blocks.push(_job_section(part));
    }
    if !report.providers.is_empty() {
        blocks.push(_providers_section(&report.providers));
    }
    if !report.used.is_empty() {
        blocks.push(_used_section(&report.used));
    }
    blocks.join("\n\n") + "\n"
}

fn _text(text: Option<&str>) -> String {
    match text {
        Some(text) if !text.trim().is_empty() => first_line(text),
        _ => String::new(),
    }
}

fn local_format(when: f64, fmt: &str) -> String {
    Local
        .timestamp_opt(when as i64, 0)
        .single()
        .expect("local time")
        .format(fmt)
        .to_string()
}

fn _clock(when: f64, at: f64) -> String {
    let fmt = if when - at > 20.0 * 3600.0 {
        "%a %H:%M"
    } else {
        "%H:%M"
    };
    local_format(when, fmt)
}

fn _needs(db: &Rc<Database>, at: f64) -> Result<Vec<Need>, ReportError> {
    let _ = at;
    let mut needs: Vec<Need> = Vec::new();
    if db.flag("kill")?.is_some_and(|value| !value.is_empty()) {
        needs.push(Need {
            what: "the office is stopped".to_string(),
            how: "ai-council resume".to_string(),
        });
    } else if db.flag("paused")?.is_some_and(|value| !value.is_empty()) {
        needs.push(Need {
            what: "the office is paused".to_string(),
            how: "ai-council resume".to_string(),
        });
    }
    needs.extend(_task_needs(db)?);
    needs.extend(_pull_needs(db)?);
    needs.extend(_ready_job_needs(db)?);
    needs.extend(_provider_needs(db)?);
    Ok(needs)
}

fn _task_needs(db: &Rc<Database>) -> Result<Vec<Need>, ReportError> {
    let allowed: HashSet<String> = TaskStore::new(Rc::clone(db))
        .for_person(None)?
        .into_iter()
        .map(|task| task.id)
        .collect();
    let mut needs: Vec<Need> = Vec::new();
    for (state, command) in [
        (TaskState::NeedsApproval, "approve"),
        (TaskState::NeedsHelp, "retry"),
    ] {
        let rows = db.all(
            "SELECT id, reason, json_extract(contract, '$.objective') AS objective FROM tasks \
             WHERE state = ? ORDER BY created_at, id",
            &[&state.as_str()],
        )?;
        for row in rows {
            let id: String = row.get("id");
            if !allowed.contains(&id) {
                continue;
            }
            let objective: Option<String> = row.get("objective");
            let reason: Option<String> = row.get("reason");
            needs.push(Need {
                what: format!(
                    "“{}”: {}",
                    _text(objective.as_deref()),
                    _text(reason.as_deref())
                ),
                how: format!("ai-council {command} {id}"),
            });
        }
    }
    Ok(needs)
}

fn _pull_needs(db: &Rc<Database>) -> Result<Vec<Need>, ReportError> {
    let rows = db.all(
        "SELECT p.job_id, p.number, p.url, p.note, j.objective FROM pull_requests p \
         JOIN jobs j ON j.id = p.job_id WHERE p.state = ? ORDER BY j.created_at, j.id",
        &[&PullState::Person.as_str()],
    )?;
    let mut needs = Vec::new();
    for row in rows {
        let job_id: String = row.get("job_id");
        let number: Option<i64> = row.get("number");
        let url: String = row.get("url");
        let note: Option<String> = row.get("note");
        let objective: Option<String> = row.get("objective");
        let note = _text(note.as_deref());
        let (what, how) = match number {
            Some(number) if number != 0 => (
                format!("pull request {number}: {note}"),
                url,
            ),
            _ => (
                format!(
                    "the pull request of “{}”: {note}",
                    _text(objective.as_deref())
                ),
                format!("ai-council deliver {job_id}"),
            ),
        };
        needs.push(Need { what, how });
    }
    Ok(needs)
}

fn _ready_job_needs(db: &Rc<Database>) -> Result<Vec<Need>, ReportError> {
    let rows = db.all(
        "SELECT j.id, j.objective FROM jobs j WHERE j.state = ? \
         AND EXISTS (SELECT 1 FROM tasks t WHERE t.job_id = j.id AND t.state = ? \
         AND json_extract(t.contract, '$.kind') IN ('implement', 'test', 'document')) \
         AND NOT EXISTS (SELECT 1 FROM pull_requests p WHERE p.job_id = j.id) \
         AND NOT EXISTS (SELECT 1 FROM events e WHERE e.job_id = j.id AND e.kind = 'job.delivered') \
         ORDER BY j.created_at, j.id",
        &[
            &JobState::Finished.as_str(),
            &TaskState::Completed.as_str(),
        ],
    )?;
    let mut needs = Vec::new();
    for row in rows {
        let id: String = row.get("id");
        let objective: Option<String> = row.get("objective");
        needs.push(Need {
            what: format!("“{}” is ready", _text(objective.as_deref())),
            how: format!("ai-council deliver {id}"),
        });
    }
    Ok(needs)
}

fn _provider_needs(db: &Rc<Database>) -> Result<Vec<Need>, ReportError> {
    let rows = db.all(
        "SELECT name, detail FROM providers WHERE paused = 1 ORDER BY name",
        &[],
    )?;
    let mut needs = Vec::new();
    for row in rows {
        let name: String = row.get("name");
        let detail: Option<String> = row.get("detail");
        let detail = _text(detail.as_deref());
        let what = format!(
            "{name} is paused{}",
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        );
        needs.push(Need {
            what,
            how: format!("ai-council resume {name}"),
        });
    }
    Ok(needs)
}

fn _jobs(
    db: &Rc<Database>,
    settings: &Settings,
    since: f64,
    at: f64,
) -> Result<Vec<JobPart>, ReportError> {
    let rows = db.all(
        "SELECT id FROM jobs WHERE state IN (?, ?) \
         OR EXISTS (SELECT 1 FROM events e WHERE e.job_id = jobs.id AND e.at >= ?) \
         ORDER BY created_at, id",
        &[
            &JobState::Active.as_str(),
            &JobState::Paused.as_str(),
            &since,
        ],
    )?;
    let pulls: HashMap<String, Pull> = Pulls::new(Rc::clone(db))
        .all()?
        .into_iter()
        .map(|pull| (pull.job_id.clone(), pull))
        .collect();
    let mut parts = Vec::new();
    for row in rows {
        let job_id: String = row.get("id");
        let mut metrics = job_metrics(db, settings, &job_id, at)?;
        metrics.objective = _text(Some(&metrics.objective));
        let (completed, failed, parked) = _task_lines(db, &job_id, since, at)?;
        parts.push(JobPart {
            result: _result(db, &job_id, &metrics, pulls.get(&job_id))?,
            metrics,
            completed,
            failed,
            parked,
            decisions: _decision_lines(db, &job_id, since)?,
            alone: _alone_lines(db, &job_id, since)?,
        });
    }
    Ok(parts)
}

fn _task_lines(
    db: &Rc<Database>,
    job_id: &str,
    since: f64,
    at: f64,
) -> Result<(Vec<Line>, Vec<Line>, Vec<Line>), ReportError> {
    let rows = db.all(
        "SELECT state, reason, agent_id, not_before, updated_at, json_extract(contract, '$.kind') AS kind, \
         json_extract(contract, '$.objective') AS objective FROM tasks WHERE job_id = ? \
         ORDER BY updated_at, rowid",
        &[&job_id],
    )?;
    let mut completed = Vec::new();
    let mut failed = Vec::new();
    let mut parked = Vec::new();
    for row in rows {
        let state: String = row.get("state");
        let reason: Option<String> = row.get("reason");
        let agent_id: Option<String> = row.get("agent_id");
        let not_before: f64 = row.get("not_before");
        let updated_at: f64 = row.get("updated_at");
        let kind: Option<String> = row.get("kind");
        let objective: Option<String> = row.get("objective");
        let title = _text(objective.as_deref());
        let reason = _text(reason.as_deref());
        let reported = kind.as_deref().is_some_and(|kind| {
            CHANGE_KINDS.contains(&kind) || kind == "research"
        }) && updated_at >= since;
        if state == TaskState::Completed.as_str() && reported {
            completed.push(Line {
                title,
                note: _text(agent_id.as_deref()),
            });
        } else if state == TaskState::Failed.as_str() && reported {
            failed.push(Line {
                title,
                note: reason,
            });
        } else if state == TaskState::WaitingQuota.as_str() {
            let later = if not_before > at {
                format!("goes on at {}", _clock(not_before, at))
            } else {
                String::new()
            };
            let note = [reason, later]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            parked.push(Line { title, note });
        }
    }
    Ok((completed, failed, parked))
}

fn _decision_lines(
    db: &Rc<Database>,
    job_id: &str,
    since: f64,
) -> Result<Vec<Line>, ReportError> {
    let rows = db.all(
        "SELECT d.title, d.body FROM decisions d WHERE d.job_id = ? AND d.created_at >= ? \
         AND NOT EXISTS (SELECT 1 FROM decisions o WHERE o.supersedes = d.id) \
         ORDER BY d.created_at, d.id",
        &[&job_id, &since],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let title: Option<String> = row.get("title");
            let body: Option<String> = row.get("body");
            Line {
                title: _text(title.as_deref()),
                note: _text(body.as_deref()),
            }
        })
        .collect())
}

fn _alone_lines(
    db: &Rc<Database>,
    job_id: &str,
    since: f64,
) -> Result<Vec<Line>, ReportError> {
    let kinds = vec!["?"; ALONE.len()].join(", ");
    let sql = format!(
        "SELECT json_extract(t.contract, '$.objective') AS objective, json_extract(e.data, '$.text') AS text \
         FROM events e JOIN tasks t ON t.id = e.task_id WHERE e.job_id = ? AND e.kind IN ({kinds}) \
         AND e.at >= ? GROUP BY e.task_id, text ORDER BY min(e.at), min(e.seq)"
    );
    let mut params: Vec<&dyn rusqlite::ToSql> = vec![&job_id];
    for kind in ALONE {
        params.push(kind);
    }
    params.push(&since);
    let rows = db.all(&sql, &params)?;
    Ok(rows
        .iter()
        .map(|row| {
            let objective: Option<String> = row.get("objective");
            let text: Option<String> = row.get("text");
            Line {
                title: _text(objective.as_deref()),
                note: _text(text.as_deref()),
            }
        })
        .collect())
}

fn _result(
    db: &Rc<Database>,
    job_id: &str,
    metrics: &JobMetrics,
    pull: Option<&Pull>,
) -> Result<String, ReportError> {
    if let Some(pull) = pull {
        let name = match pull.number {
            Some(number) if number != 0 => format!("pull request {number}"),
            _ => "the pull request".to_string(),
        };
        return Ok(format!("{name} {}", doing(pull.state, pull.number)));
    }
    let branch = db.value::<String>(
        "SELECT json_extract(data, '$.branch') FROM events \
         WHERE job_id = ? AND kind = 'job.delivered' ORDER BY at DESC, seq DESC LIMIT 1",
        &[&job_id],
    )?;
    if let Some(branch) = branch {
        return Ok(format!("delivered as {}", _text(Some(&branch))));
    }
    if metrics.state == JobState::Finished {
        return Ok(if metrics.completed != 0 {
            "ready to be delivered".to_string()
        } else {
            "nothing was changed".to_string()
        });
    }
    if metrics.state == JobState::Cancelled {
        return Ok("cancelled".to_string());
    }
    if metrics.state == JobState::Paused {
        return Ok("paused".to_string());
    }
    Ok("in progress".to_string())
}

fn _providers(db: &Rc<Database>, at: f64) -> Result<Vec<Line>, ReportError> {
    let rows = db.all(
        "SELECT name, paused, down_until, detail FROM providers WHERE paused = 1 OR down_until > ? ORDER BY name",
        &[&at],
    )?;
    let mut lines = Vec::new();
    for row in rows {
        let name: String = row.get("name");
        let paused: i64 = row.get("paused");
        let down_until: f64 = row.get("down_until");
        let detail: Option<String> = row.get("detail");
        let mut note = if paused != 0 {
            "paused".to_string()
        } else {
            format!("not available until {}", _clock(down_until, at))
        };
        let detail = _text(detail.as_deref());
        if !detail.is_empty() {
            note += &format!(": {detail}");
        }
        lines.push(Line { title: name, note });
    }
    Ok(lines)
}

fn _used(db: &Rc<Database>, since: f64) -> Result<OrderedMap<Use>, ReportError> {
    let rows = db.all(
        "SELECT provider, count(*) AS turns, sum(requests) AS requests, sum(input_tokens) AS input_tokens, \
         sum(output_tokens) AS output_tokens FROM attempts WHERE started_at >= ? GROUP BY provider",
        &[&since],
    )?;
    let mut used = OrderedMap::new();
    for row in rows {
        used.insert(
            row.get("provider"),
            Use {
                turns: row.get::<Option<i64>>("turns").unwrap_or(0),
                requests: row.get::<Option<i64>>("requests").unwrap_or(0),
                input_tokens: row.get::<Option<i64>>("input_tokens").unwrap_or(0),
                output_tokens: row.get::<Option<i64>>("output_tokens").unwrap_or(0),
            },
        );
    }
    Ok(used)
}

fn _stamp(at: f64) -> String {
    local_format(at, "%a %H:%M")
}

fn _span(seconds: f64) -> String {
    let minutes = ((seconds / 60.0).round_ties_even() as i64).max(1);
    let hours = minutes / 60;
    let rest = minutes % 60;
    if hours == 0 {
        return format!("{minutes} min");
    }
    if rest != 0 {
        format!("{hours} h {rest} min")
    } else {
        format!("{hours} h")
    }
}

fn _needs_section(needs: &[Need]) -> String {
    if needs.is_empty() {
        return "## Needs you\n\nNothing.".to_string();
    }
    let mut lines = vec!["## Needs you".to_string(), String::new()];
    for need in needs {
        let how = if need.how.starts_with("ai-council ") {
            format!("`{}`", need.how)
        } else {
            need.how.clone()
        };
        lines.push(format!("- {}: {how}", need.what));
    }
    lines.join("\n")
}

fn _line(line: &Line, parens: bool) -> String {
    if line.note.is_empty() {
        return format!("- {}", line.title);
    }
    if parens {
        format!("- {} ({})", line.title, line.note)
    } else {
        format!("- {}: {}", line.title, line.note)
    }
}

fn _job_section(part: &JobPart) -> String {
    let mut lines = vec![
        format!("## {}", part.metrics.objective),
        String::new(),
        _summary(part),
    ];
    let sections: [(&str, &[Line], bool); 5] = [
        ("Completed", &part.completed, true),
        ("Failed", &part.failed, false),
        ("Parked", &part.parked, false),
        ("Decisions", &part.decisions, false),
        ("Without you", &part.alone, false),
    ];
    for (heading, items, parens) in sections {
        if !items.is_empty() {
            lines.push(String::new());
            lines.push(format!("{heading}:"));
            for item in items {
                lines.push(_line(item, parens));
            }
        }
    }
    lines.join("\n")
}

fn _summary(part: &JobPart) -> String {
    let metrics = &part.metrics;
    let mut text = format!("{}, {}", metrics.job_id, part.result);
    if metrics.changes != 0 {
        text += &format!(
            ", {} of {} changes completed",
            metrics.completed, metrics.changes
        );
    }
    if matches!(metrics.state, JobState::Finished | JobState::Cancelled) {
        if metrics.changes != 0 {
            text += &format!(" in {}", _span(metrics.seconds));
        } else {
            text += &format!(", after {}", _span(metrics.seconds));
        }
    } else {
        text += &format!(", for {} so far", _span(metrics.seconds));
    }
    text
}

fn _providers_section(lines: &[Line]) -> String {
    let mut parts = vec!["## Providers".to_string(), String::new()];
    parts.extend(lines.iter().map(|line| _line(line, false)));
    parts.join("\n")
}

fn _commas(count: i64) -> String {
    let digits = count.unsigned_abs().to_string();
    let mut out = String::new();
    let first = digits.len() % 3;
    if first != 0 {
        out.push_str(&digits[..first]);
    }
    let mut index = first;
    while index < digits.len() {
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&digits[index..index + 3]);
        index += 3;
    }
    if count < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn _plural(count: i64, word: &str) -> String {
    format!(
        "{} {word}{}",
        _commas(count),
        if count == 1 { "" } else { "s" }
    )
}

fn _used_section(used: &OrderedMap<Use>) -> String {
    let mut lines = vec!["## Used".to_string(), String::new()];
    let mut entries: Vec<(&String, &Use)> = used.iter().collect();
    entries.sort_by(|left, right| left.0.cmp(right.0));
    for (name, use_) in entries {
        let turns = _plural(use_.turns, "turn");
        let requests = _plural(use_.requests, "request");
        lines.push(format!(
            "- {name}: {turns}, {requests}, {} tokens in, {} out",
            _commas(use_.input_tokens),
            _commas(use_.output_tokens)
        ));
    }
    lines.join("\n")
}
