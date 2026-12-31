//! Python module: `web/data.py`.
//!
//! Collects what the web page shows. Only reads the database and the artifacts folder.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::str::FromStr;

use rusqlite::types::Value as SqlValue;
use rusqlite::ToSql;
use serde::Serialize;
use serde_json::Value;

use crate::adapters::allowances::Allowances;
use crate::config::{OrderedMap, Settings};
use crate::db::{Database, DbError, Row};
use crate::models::{
    parse, Invalid, JobState, MessageType, Outcome, PullState, TaskContract, TaskState as S,
    ValidationReport, ALONE, INTERNAL,
};
use crate::orchestrator::providers::Providers;
use crate::orchestrator::pull_requests::{doing, PullError, Pulls, OVER};
use crate::orchestrator::store::{StoreError, TaskStore};
use crate::security::policy::Reach;
use crate::web::model::{
    AttemptView, EventView, JobView, MessageView, OfficeView, ProviderView, PullView,
    SpeedPoint, State, TaskDetail, TaskView, WorkerView,
};
use crate::workspace::Workspaces;

pub const MAX_JOBS: i64 = 20;
pub const MAX_MESSAGES: i64 = 100;
pub const MAX_EVENTS: i64 = 100;
pub const SPEED_WINDOW: f64 = 3600.0;
pub const SPEED_STEP: f64 = 60.0;
pub const MAX_TEXT: usize = 200_000;

#[derive(Debug, thiserror::Error)]
pub enum DataError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Pull(#[from] PullError),
    #[error(transparent)]
    Invalid(#[from] Invalid),
    #[error("{0}")]
    NotFound(String),
}

fn invalid(reason: impl Into<String>) -> DataError {
    Invalid {
        path: ".".to_string(),
        reason: reason.into(),
    }
    .into()
}

fn parse_enum<T: FromStr>(text: &str) -> Result<T, DataError>
where
    T::Err: std::fmt::Display,
{
    T::from_str(text).map_err(|error| invalid(error.to_string()))
}

fn parse_contract(text: &str) -> Result<TaskContract, DataError> {
    let value: Value = serde_json::from_str(text).map_err(|error| invalid(error.to_string()))?;
    Ok(parse(value)?)
}

fn parse_report(text: &str) -> Result<ValidationReport, DataError> {
    let value: Value = serde_json::from_str(text).map_err(|error| invalid(error.to_string()))?;
    Ok(parse(value)?)
}

fn marks(count: usize) -> String {
    vec!["?"; count].join(", ")
}

fn first_line(text: &str) -> String {
    text.split_once('\n')
        .map_or_else(|| text.to_string(), |(first, _)| first.to_string())
}

fn python_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".to_string()
        } else {
            "inf".to_string()
        };
    }
    match serde_json::Number::from_f64(value) {
        Some(number) => crate::compat::json_dumps(&Value::Number(number)),
        None => value.to_string(),
    }
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                value.to_string()
            } else if let Some(value) = number.as_u64() {
                value.to_string()
            } else if let Some(value) = number.as_f64() {
                python_float(value)
            } else {
                number.to_string()
            }
        }
        Value::String(text) => crate::compat::repr_str(text),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(python_repr).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::Object(entries) => {
            let rendered: Vec<String> = entries
                .iter()
                .map(|(key, item)| {
                    format!("{}: {}", crate::compat::repr_str(key), python_repr(item))
                })
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

fn python_str_option(value: Option<&Value>) -> String {
    match value {
        Some(value) => python_str(value),
        None => "None".to_string(),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(entries)) => !entries.is_empty(),
    }
}

fn json_number_i64(value: Option<&Value>) -> Option<i64> {
    let Value::Number(number) = value? else {
        return None;
    };
    number
        .as_i64()
        .or_else(|| number.as_u64().map(|value| value.min(i64::MAX as u64) as i64))
        .or_else(|| {
            number
                .as_f64()
                .filter(|value| value.is_finite() && value.fract() == 0.0)
                .map(|value| value as i64)
        })
}

fn json_number_f64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn short_reason(value: Option<&Value>) -> String {
    let rendered = match value {
        Some(value) if truthy(Some(value)) => python_str(value),
        _ => String::new(),
    };
    let line = first_line(&rendered);
    if line.chars().count() > 200 {
        let prefix: String = line.chars().take(197).collect();
        format!("{prefix}...")
    } else {
        line
    }
}

fn _task_view(
    row: &Row,
    contract: &TaskContract,
    depends_on: Vec<String>,
    helped: bool,
) -> Result<TaskView, DataError> {
    let state_text: String = row.get("state");
    Ok(TaskView {
        id: row.get("id"),
        job_id: row.get("job_id"),
        parent_id: row.get("parent_id"),
        depth: row.get("depth"),
        kind: contract.kind,
        role: contract.role,
        title: first_line(&contract.objective),
        state: parse_enum(&state_text)?,
        reason: row.get("reason"),
        agent_id: row.get("agent_id"),
        attempts: row.get("attempts"),
        max_attempts: contract.budget.max_attempts,
        depends_on,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        helped,
    })
}

fn _message_view(row: &Row) -> Result<MessageView, DataError> {
    let type_text: String = row.get("type");
    let read_at: Option<f64> = row.get("read_at");
    Ok(MessageView {
        id: row.get("id"),
        at: row.get("created_at"),
        job_id: row.get("job_id"),
        task_id: row.get("task_id"),
        sender: row.get("sender"),
        recipient: row.get("recipient"),
        r#type: parse_enum::<MessageType>(&type_text)?,
        body: row.get("body"),
        reply_to: row.get("reply_to"),
        read: read_at.is_some(),
    })
}

fn _read_text(path: &Path) -> String {
    if !path.is_file() {
        return String::new();
    }
    match fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            normalized.chars().take(MAX_TEXT).collect()
        }
        Err(_) => String::new(),
    }
}

fn resolve_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(found) = fs::canonicalize(&absolute) {
        return found;
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                match fs::canonicalize(&candidate) {
                    Ok(found) => resolved = found,
                    Err(_) => resolved.push(part),
                }
            }
        }
    }
    if resolved.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        resolved
    }
}

fn _artifact_file(path_text: Option<&str>, root: &Path) -> Option<PathBuf> {
    let path_text = path_text.filter(|value| !value.is_empty())?;
    let base = resolve_path(root);
    let candidate = resolve_path(Path::new(path_text));
    if candidate.starts_with(&base) && candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

fn python_sql_value(value: &SqlValue) -> String {
    match value {
        SqlValue::Null => "None".to_string(),
        SqlValue::Integer(value) => value.to_string(),
        SqlValue::Real(value) => python_float(*value),
        SqlValue::Text(text) => text.clone(),
        SqlValue::Blob(bytes) => crate::compat::repr_str(&String::from_utf8_lossy(bytes)),
    }
}

/// A short text that changes whenever `state` could have changed, apart from the time and from whether the
/// office is open: built from the highest `seq` of `events` and of `answers`, the highest `updated_at` of `gauges`,
/// `flags` and `providers`, the number of flags, the number of attempts that ended, and the number of messages that
/// were read. Must stay cheap, because the page asks every two seconds.
pub fn revision(db: &Rc<Database>) -> Result<String, DataError> {
    let sql = concat!(
        "SELECT",
        " (SELECT coalesce(max(seq), 0) FROM events),",
        " (SELECT coalesce(max(seq), 0) FROM answers),",
        " (SELECT coalesce(max(updated_at), 0) FROM gauges),",
        " (SELECT coalesce(max(updated_at), 0) FROM flags),",
        " (SELECT coalesce(max(updated_at), 0) FROM providers),",
        " (SELECT count(*) FROM flags),",
        " (SELECT count(*) FROM attempts WHERE ended_at IS NOT NULL),",
        " (SELECT count(*) FROM messages WHERE read_at IS NOT NULL)",
    );
    let row = db.one(sql, &[])?;
    Ok(match row {
        Some(row) => (0..row.len())
            .map(|index| row.value_at(index).map(python_sql_value).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("|"),
        None => String::new(),
    })
}

/// Everything on the main page at the time `at`.
///
/// - office: "stopped" if the flag `kill` is set, else "closed" if not `office_open`, else "paused" if the flag
///   `paused` is set, else "open". pressure is the flag `pressure`, only while the office is open.
/// - jobs: the newest MAX_JOBS, newest first. branch: `Workspaces.branch(job.id)`.
/// - tasks: of these jobs, all kinds and states, in this order: job by job as in `jobs`, within a job parents before
///   their children and children directly below their parent, siblings by created_at and id.
/// - workers: first those of `settings.agents` whose provider is switched on, then agents that are not configured but
///   have a RUNNING task; those are extra workers. Role, provider and model of every worker come from
///   `settings.staff`; leave out ids that it does not know. `task_id` is the RUNNING task whose agent it is. since,
///   requests and tokens belong to the attempt of that task that has not ended; count its rows in `answers`.
/// - providers: as in `quota` in `cli/views.py`; next_try only while waiting. The live numbers come from `gauges`.
/// - speed: per provider that has a row in `gauges`, one point per SPEED_STEP seconds from `at - SPEED_WINDOW` to
///   `at`, oldest first and without gaps: intervals without answers have speed None, in_flight 0 and answers 0.
///   While the office is open, the last interval has at least the requests in flight now.
///   Interval starts are multiples of SPEED_STEP; the last interval contains `at`.
/// - messages: the newest MAX_MESSAGES of these jobs, newest first. read: whether read_at is set.
/// - events: the newest MAX_EVENTS for which `describe` returns something, newest first.
pub fn state(
    db: &Rc<Database>,
    settings: &Settings,
    office_open: bool,
    at: f64,
) -> Result<State, DataError> {
    let job_rows = db.all(
        "SELECT * FROM jobs ORDER BY created_at DESC, rowid DESC LIMIT ?",
        &[&MAX_JOBS],
    )?;
    let for_person: HashSet<String> = TaskStore::new(Rc::clone(db))
        .for_person(None)?
        .into_iter()
        .map(|task| task.id)
        .collect();
    let mut jobs = Vec::new();
    let mut tasks: Vec<TaskView> = Vec::new();
    for row in &job_rows {
        let job_id: String = row.get("id");
        let mine = _tasks_of(db, &job_id, &for_person)?;
        jobs.push(_job_view(row, &mine)?);
        tasks.extend(mine);
    }
    let gauge_rows = db.all("SELECT * FROM gauges", &[])?;
    let mut gauges: OrderedMap<Row> = OrderedMap::new();
    for row in gauge_rows {
        gauges.insert(row.get("provider"), row);
    }
    let mut providers = Vec::new();
    for (name, config) in settings.providers.iter() {
        if !config.enabled {
            continue;
        }
        let gauge = gauges.get(name);
        providers.push(_provider(db, name, config.reach, gauge, at)?);
    }
    let mut speed = OrderedMap::new();
    for (name, gauge) in gauges.iter() {
        let points = _speed(db, name, if office_open { Some(gauge) } else { None }, at)?;
        speed.insert(name.clone(), points);
    }
    let job_ids: Vec<String> = jobs.iter().map(|job| job.id.clone()).collect();
    Ok(State {
        now: at,
        office: _office(db, office_open)?,
        jobs,
        tasks,
        workers: _workers(db, settings, at)?,
        providers,
        speed,
        messages: _messages(db, &job_ids)?,
        events: events(db, None)?,
        pulls: _pulls(db, &job_ids)?,
    })
}

fn _office(db: &Rc<Database>, office_open: bool) -> Result<OfficeView, DataError> {
    let flag = |name: &str| -> Result<Option<String>, DataError> { Ok(db.flag(name)?) };
    if flag("kill")?.is_some_and(|value| !value.is_empty()) {
        return Ok(OfficeView {
            state: "stopped".to_string(),
            pressure: None,
        });
    }
    if !office_open {
        return Ok(OfficeView {
            state: "closed".to_string(),
            pressure: None,
        });
    }
    let paused = flag("paused")?.is_some_and(|value| !value.is_empty());
    Ok(OfficeView {
        state: if paused { "paused" } else { "open" }.to_string(),
        pressure: db.flag("pressure")?,
    })
}

fn _job_view(row: &Row, tasks: &[TaskView]) -> Result<JobView, DataError> {
    let counted: Vec<&TaskView> = tasks
        .iter()
        .filter(|task| !INTERNAL.contains(&task.kind) && task.state != S::Cancelled)
        .collect();
    let state_text: String = row.get("state");
    let id: String = row.get("id");
    Ok(JobView {
        branch: Workspaces::branch(&id, None),
        id,
        project: row.get("project"),
        objective: row.get("objective"),
        state: parse_enum::<JobState>(&state_text)?,
        created_at: row.get("created_at"),
        deadline: row.get("deadline"),
        done: counted
            .iter()
            .filter(|task| task.state == S::Completed)
            .count() as i64,
        total: counted.len() as i64,
    })
}

fn _tasks_of(
    db: &Rc<Database>,
    job_id: &str,
    for_person: &HashSet<String>,
) -> Result<Vec<TaskView>, DataError> {
    let mut needs: HashMap<String, Vec<String>> = HashMap::new();
    let dep_rows = db.all(
        "SELECT * FROM task_deps WHERE task_id IN (SELECT id FROM tasks WHERE job_id = ?) ORDER BY depends_on",
        &[&job_id],
    )?;
    for row in dep_rows {
        let task_id: String = row.get("task_id");
        let depends_on: String = row.get("depends_on");
        needs.entry(task_id).or_default().push(depends_on);
    }
    let mut below: HashMap<Option<String>, Vec<TaskView>> = HashMap::new();
    let rows = db.all(
        "SELECT * FROM tasks WHERE job_id = ? ORDER BY created_at, id",
        &[&job_id],
    )?;
    for row in rows {
        let contract = parse_contract(&row.get::<String>("contract"))?;
        let id: String = row.get("id");
        let state_text: String = row.get("state");
        let state = parse_enum::<S>(&state_text)?;
        let helped = state == S::NeedsHelp && !for_person.contains(&id);
        let depends_on = needs.get(&id).cloned().unwrap_or_default();
        let parent_id: Option<String> = row.get("parent_id");
        let view = _task_view(&row, &contract, depends_on, helped)?;
        below.entry(parent_id).or_default().push(view);
    }
    let mut found = Vec::new();
    let mut waiting = below.remove(&None).unwrap_or_default();
    waiting.reverse();
    while let Some(task) = waiting.pop() {
        let id = task.id.clone();
        found.push(task);
        if let Some(mut children) = below.remove(&Some(id)) {
            children.reverse();
            waiting.extend(children);
        }
    }
    Ok(found)
}

fn _workers(db: &Rc<Database>, settings: &Settings, at: f64) -> Result<Vec<WorkerView>, DataError> {
    let mut running: HashMap<String, Row> = HashMap::new();
    for row in db.all(
        "SELECT a.id, a.agent_id, a.task_id, a.started_at FROM attempts a JOIN tasks t ON t.id = a.task_id WHERE a.ended_at IS NULL AND t.state = 'RUNNING' ORDER BY a.started_at",
        &[],
    )? {
        let agent_id: String = row.get("agent_id");
        running.insert(agent_id, row);
    }
    let mut turns: HashMap<String, i64> = HashMap::new();
    let since = at - 86400.0;
    for row in db.all(
        "SELECT agent_id, count(*) FROM attempts WHERE ended_at >= ? GROUP BY agent_id",
        &[&since],
    )? {
        let agent_id: String = row.get(0);
        turns.insert(agent_id, row.get(1));
    }
    let mut unread: HashMap<String, i64> = HashMap::new();
    for row in db.all(
        "SELECT recipient, count(*) FROM messages WHERE read_at IS NULL GROUP BY recipient",
        &[],
    )? {
        let recipient: String = row.get(0);
        unread.insert(recipient, row.get(1));
    }
    let off: HashSet<String> = settings
        .providers
        .iter()
        .filter(|(_, provider)| !provider.enabled)
        .map(|(name, _)| name.clone())
        .collect();
    let own: Vec<String> = settings
        .agents
        .iter()
        .filter(|(_, agent)| !off.contains(&agent.provider))
        .map(|(name, _)| name.clone())
        .collect();
    let extra: BTreeSet<String> = running
        .keys()
        .filter(|id| !settings.agents.contains_key(*id))
        .cloned()
        .collect();
    let staff = settings.staff();
    let mut found = Vec::new();
    for id in own.into_iter().chain(extra) {
        let Some(agent) = staff.get(&id) else {
            continue;
        };
        let attempt = running.get(&id);
        let (requests, tokens) = match attempt {
            Some(attempt) => {
                let id: String = attempt.get("id");
                _used(db, &id)?
            }
            None => (0, 0),
        };
        found.push(WorkerView {
            extra: !settings.agents.contains_key(&id),
            task_id: attempt.map(|attempt| attempt.get("task_id")),
            since: attempt.map(|attempt| attempt.get("started_at")),
            requests,
            tokens,
            turns: turns.get(&id).copied().unwrap_or(0),
            unread: unread.get(&id).copied().unwrap_or(0),
            id,
            role: agent.role,
            provider: agent.provider,
            model: agent.model,
        });
    }
    Ok(found)
}

/// Requests and tokens of an attempt that has not ended; afterwards they are stored with the attempt.
fn _used(db: &Rc<Database>, attempt_id: &str) -> Result<(i64, i64), DataError> {
    let row = db.one(
        "SELECT count(*), coalesce(sum(input_tokens + output_tokens), 0) FROM answers WHERE attempt_id = ?",
        &[&attempt_id],
    )?;
    Ok(match row {
        Some(row) => (row.get(0), row.get(1)),
        None => (0, 0),
    })
}

fn _provider(
    db: &Rc<Database>,
    name: &str,
    reach: Reach,
    gauge: Option<&Row>,
    at: f64,
) -> Result<ProviderView, DataError> {
    let status = Providers::new(Rc::clone(db)).status(name)?;
    let waiting = !status.paused && status.down_until > at;
    let cutoff = at - 86400.0;
    let used = db.one(
        "SELECT coalesce(sum(requests), 0), coalesce(sum(input_tokens + output_tokens), 0) FROM attempts WHERE provider = ? AND started_at >= ?",
        &[&name, &cutoff],
    )?;
    let (requests_24h, tokens_24h) = match used {
        Some(row) => (row.get(0), row.get(1)),
        None => (0, 0),
    };
    let mut limit = None;
    let mut in_flight = 0;
    let mut gauge_waiting = 0;
    let mut speed = None;
    let mut normal_speed = None;
    if let Some(gauge) = gauge {
        limit = Some(gauge.get("limit"));
        in_flight = gauge.get("in_flight");
        gauge_waiting = gauge.get("waiting");
        speed = gauge.get("speed");
        normal_speed = gauge.get("normal_speed");
    }
    let left = Allowances::new(Rc::clone(db))
        .known(name)?
        .into_iter()
        .map(|allowance| allowance.left())
        .collect();
    Ok(ProviderView {
        name: name.to_string(),
        reach,
        state: if status.paused {
            "paused"
        } else if waiting {
            "waiting"
        } else {
            "available"
        }
        .to_string(),
        detail: status.detail,
        next_try: if waiting {
            Some(status.down_until)
        } else {
            None
        },
        reset_known: status.reset_known,
        limit,
        in_flight,
        waiting: gauge_waiting,
        speed,
        normal_speed,
        requests_24h,
        left,
        tokens_24h,
    })
}

fn _speed(
    db: &Rc<Database>,
    provider: &str,
    gauge: Option<&Row>,
    at: f64,
) -> Result<Vec<SpeedPoint>, DataError> {
    let cutoff = at - SPEED_WINDOW - SPEED_STEP;
    let rows = db.all(
        "SELECT at, speed, in_flight FROM answers WHERE provider = ? AND at >= ?",
        &[&provider, &cutoff],
    )?;
    let tuples: Vec<(f64, Option<f64>, i64)> = rows
        .iter()
        .map(|row| (row.get("at"), row.get("speed"), row.get("in_flight")))
        .collect();
    let mut points = median_points(&tuples, at);
    if let Some(gauge) = gauge {
        let last = points.last_mut().expect("at least one speed point");
        last.in_flight = last.in_flight.max(gauge.get("in_flight"));
    }
    Ok(points)
}

fn _pulls(db: &Rc<Database>, job_ids: &[String]) -> Result<Vec<PullView>, DataError> {
    let shown: HashSet<&str> = job_ids.iter().map(String::as_str).collect();
    let mut found = Vec::new();
    for pull in Pulls::new(Rc::clone(db)).all()? {
        if !shown.contains(pull.job_id.as_str()) {
            continue;
        }
        found.push(PullView {
            job_id: pull.job_id,
            number: pull.number,
            url: pull.url,
            title: pull.title,
            needs_person: pull.state == PullState::Person,
            over: OVER.contains(&pull.state),
            doing: doing(pull.state, pull.number).to_string(),
            note: pull.note,
        });
    }
    Ok(found)
}

fn _messages(db: &Rc<Database>, job_ids: &[String]) -> Result<Vec<MessageView>, DataError> {
    if job_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT * FROM messages WHERE job_id IN ({}) ORDER BY created_at DESC, id DESC LIMIT ?",
        marks(job_ids.len())
    );
    let limit = MAX_MESSAGES;
    let mut params: Vec<&dyn ToSql> = job_ids
        .iter()
        .map(|job_id| job_id as &dyn ToSql)
        .collect();
    params.push(&limit);
    db.all(&sql, &params)?
        .iter()
        .map(_message_view)
        .collect()
}

/// One event as (text, level) for a person, or None if it is not worth showing. `title` is the task's title.
pub fn describe<D: Serialize + ?Sized>(
    kind: &str,
    agent: Option<&str>,
    data: &D,
    title: &str,
) -> Result<Option<(String, String)>, DataError> {
    let value = serde_json::to_value(data).map_err(|error| invalid(error.to_string()))?;
    _describe(kind, agent, &value, title)
}

fn _describe(
    kind: &str,
    agent: Option<&str>,
    data: &Value,
    title: &str,
) -> Result<Option<(String, String)>, DataError> {
    let field = |name: &str| data.get(name);
    let agent_name = || agent.unwrap_or("None");
    if kind == "task.state" {
        let old = field("old").and_then(Value::as_str);
        let new = field("new").and_then(Value::as_str);
        let reason = short_reason(field("reason"));
        let suffix = if reason.is_empty() {
            String::new()
        } else {
            format!(" ({reason})")
        };
        let found = match new {
            Some("RUNNING") => Some((format!("{} started: {title}", agent_name()), "info")),
            Some("COMPLETED") => Some((format!("Done: {title}"), "good")),
            Some("FAILED") => Some((format!("Failed: {title}{suffix}"), "bad")),
            Some("NEEDS_HELP") => Some((format!("Needs help: {title}{suffix}"), "bad")),
            Some("NEEDS_APPROVAL") => Some((format!("Needs your approval: {title}"), "bad")),
            Some("VALIDATING") => Some((format!("Checking: {title}"), "info")),
            Some("REVIEWING") => Some((format!("In review: {title}"), "info")),
            Some("CANCELLED") => Some((format!("Cancelled: {title}"), "info")),
            Some("WAITING_QUOTA") => Some((format!("Waits: {title}{suffix}"), "info")),
            Some("READY") if matches!(old, Some("VALIDATING") | Some("REVIEWING")) => {
                Some((format!("Once more: {title}{suffix}"), "info"))
            }
            _ => None,
        };
        return Ok(found.map(|(text, level)| (text, level.to_string())));
    }
    if kind == "task.delegated" {
        if agent == Some("orchestrator") {
            return Ok(None);
        }
        return Ok(Some((
            format!("{} handed on: {title}", agent_name()),
            "info".to_string(),
        )));
    }
    if kind == "message.sent" {
        return Ok(Some((
            format!(
                "{} wrote to {}",
                agent_name(),
                python_str_option(field("recipient"))
            ),
            "info".to_string(),
        )));
    }
    if kind == "job.created" {
        return Ok(Some((
            format!("New job: {}", python_str_option(field("objective"))),
            "info".to_string(),
        )));
    }
    if kind == "job.merged" {
        return Ok(Some((format!("Merged: {title}"), "good".to_string())));
    }
    if kind == "job.state" {
        return Ok(match field("state").and_then(Value::as_str) {
            Some("FINISHED") => Some(("Job finished".to_string(), "good".to_string())),
            Some("CANCELLED") => Some(("Job cancelled".to_string(), "info".to_string())),
            _ => None,
        });
    }
    if let Some(rest) = kind.strip_prefix("pull.") {
        let state = parse_enum::<PullState>(rest)?;
        let number = json_number_i64(field("number"));
        let note = field("note");
        let number_part = number
            .filter(|number| *number != 0)
            .map(|number| format!(" {number}"))
            .unwrap_or_default();
        let note_part = if truthy(note) {
            format!(": {}", python_str(note.expect("truthy value")))
        } else {
            String::new()
        };
        let text = format!(
            "Pull request{number_part} {}{note_part}",
            doing(state, number)
        );
        let level = match state {
            PullState::Merged => "good",
            PullState::Person => "bad",
            _ => "info",
        };
        return Ok(Some((text, level.to_string())));
    }
    if kind == "provider.status" {
        let name = python_str_option(field("name"));
        if truthy(field("paused")) {
            return Ok(Some((format!("{name} is paused"), "info".to_string())));
        }
        let failures = json_number_f64(field("failures")).unwrap_or(0.0);
        if failures > 0.0 {
            let detail = match field("detail") {
                Some(detail) => python_str(detail),
                None => String::new(),
            };
            return Ok(Some((
                format!("{name} does not answer: {detail}"),
                "bad".to_string(),
            )));
        }
        return Ok(Some((format!("{name} is available"), "good".to_string())));
    }
    if ALONE.contains(&kind) {
        let level = if kind == "task.rescued" || kind == "task.restarted" {
            "info"
        } else {
            "bad"
        };
        return Ok(Some((
            format!("{title}: {}", short_reason(field("text"))),
            level.to_string(),
        )));
    }
    Ok(None)
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let count = values.len();
    if count % 2 == 1 {
        values[count / 2]
    } else {
        (values[count / 2 - 1] + values[count / 2]) / 2.0
    }
}

/// The points of one provider for `state`, from (at, speed, in_flight) of its answers in any order.
pub fn median_points(rows: &[(f64, Option<f64>, i64)], at: f64) -> Vec<SpeedPoint> {
    let last = (at / SPEED_STEP).floor() as i64;
    let first = last - crate::compat::round_half_even(SPEED_WINDOW / SPEED_STEP);
    let count = (last - first + 1) as usize;
    let mut points: Vec<SpeedPoint> = (0..count)
        .map(|offset| SpeedPoint {
            at: (first + offset as i64) as f64 * SPEED_STEP,
            speed: None,
            in_flight: 0,
            answers: 0,
        })
        .collect();
    let mut speeds: Vec<Vec<f64>> = vec![Vec::new(); count];
    for (when, speed, in_flight) in rows {
        let index = (when / SPEED_STEP).floor() as i64;
        if index < first || index > last {
            continue;
        }
        let slot = (index - first) as usize;
        points[slot].answers += 1;
        points[slot].in_flight = points[slot].in_flight.max(*in_flight);
        if let Some(speed) = speed {
            speeds[slot].push(*speed);
        }
    }
    for (slot, values) in speeds.iter_mut().enumerate() {
        if !values.is_empty() {
            points[slot].speed = Some(median(values));
        }
    }
    points
}

/// The newest events as described in `state`. Looks through at most 20 * limit rows.
pub fn events(db: &Rc<Database>, limit: Option<i64>) -> Result<Vec<EventView>, DataError> {
    let limit = limit.unwrap_or(MAX_EVENTS);
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let look = limit.saturating_mul(20);
    let rows = db.all(
        "SELECT * FROM events ORDER BY seq DESC LIMIT ?",
        &[&look],
    )?;
    let task_ids: BTreeSet<String> = rows
        .iter()
        .filter_map(|row| row.get::<Option<String>>("task_id"))
        .collect();
    let mut titles: HashMap<String, String> = HashMap::new();
    if !task_ids.is_empty() {
        let ids: Vec<String> = task_ids.into_iter().collect();
        let sql = format!(
            "SELECT id, contract FROM tasks WHERE id IN ({})",
            marks(ids.len())
        );
        let params: Vec<&dyn ToSql> = ids.iter().map(|id| id as &dyn ToSql).collect();
        for row in db.all(&sql, &params)? {
            let id: String = row.get("id");
            let contract_text: String = row.get("contract");
            let contract: Value =
                serde_json::from_str(&contract_text).map_err(|error| invalid(error.to_string()))?;
            let objective = contract
                .get("objective")
                .and_then(Value::as_str)
                .unwrap_or("");
            titles.insert(id, first_line(objective));
        }
    }
    let mut found = Vec::new();
    for row in rows {
        let kind: String = row.get("kind");
        let agent: Option<String> = row.get("agent_id");
        let data_text: String = row.get("data");
        let data: Value =
            serde_json::from_str(&data_text).map_err(|error| invalid(error.to_string()))?;
        let task_id: Option<String> = row.get("task_id");
        let title = task_id
            .as_ref()
            .and_then(|id| titles.get(id))
            .cloned()
            .unwrap_or_default();
        let description = _describe(&kind, agent.as_deref(), &data, &title)?;
        let Some((text, level)) = description else {
            continue;
        };
        found.push(EventView {
            seq: row.get("seq"),
            at: row.get("at"),
            text,
            level,
            job_id: row.get("job_id"),
            task_id,
        });
        if found.len() as i64 == limit {
            break;
        }
    }
    Ok(found)
}

/// One task for the side panel. NotFound if there is none.
///
/// - checks: the `run` of each validation command.
/// - attempts: by number. requests and tokens (input plus output): the stored numbers, and while the attempt has not
///   ended the sum over its rows in `answers`.
/// - result: `<settings.artifacts>/<job id>/<task id>/<attempt id>/result.md` of the last attempt with outcome 'ok'.
/// - patch: the file named by `patch_path` of the last validation; only if it lies inside `settings.artifacts` after
///   resolving links. Missing files give "". Both texts are cut after MAX_TEXT characters.
/// - messages: of this task, oldest first.
pub fn task_detail(
    db: &Rc<Database>,
    settings: &Settings,
    task_id: &str,
) -> Result<TaskDetail, DataError> {
    let row = db
        .one("SELECT * FROM tasks WHERE id = ?", &[&task_id])?
        .ok_or_else(|| DataError::NotFound(format!("no such task: {task_id}")))?;
    let contract = parse_contract(&row.get::<String>("contract"))?;
    let dep_rows = db.all(
        "SELECT depends_on FROM task_deps WHERE task_id = ? ORDER BY depends_on",
        &[&task_id],
    )?;
    let depends_on: Vec<String> = dep_rows
        .iter()
        .map(|row| row.get("depends_on"))
        .collect();
    let job_id: String = row.get("job_id");
    let for_person: HashSet<String> = TaskStore::new(Rc::clone(db))
        .for_person(Some(&job_id))?
        .into_iter()
        .map(|task| task.id)
        .collect();
    let state_text: String = row.get("state");
    let state = parse_enum::<S>(&state_text)?;
    let helped = state == S::NeedsHelp && !for_person.contains(task_id);
    let task = _task_view(&row, &contract, depends_on, helped)?;

    let attempt_rows = db.all(
        "SELECT * FROM attempts WHERE task_id = ? ORDER BY number",
        &[&task_id],
    )?;
    let mut attempts = Vec::new();
    let mut last_ok: Option<String> = None;
    for attempt in &attempt_rows {
        let id: String = attempt.get("id");
        let mut requests: i64 = attempt.get("requests");
        let mut tokens: i64 =
            attempt.get::<i64>("input_tokens") + attempt.get::<i64>("output_tokens");
        let ended_at: Option<f64> = attempt.get("ended_at");
        if ended_at.is_none() {
            let (used_requests, used_tokens) = _used(db, &id)?;
            requests = used_requests;
            tokens = used_tokens;
        }
        let outcome_text: Option<String> = attempt.get("outcome");
        let outcome = match outcome_text.as_deref() {
            Some(text) => Some(parse_enum::<Outcome>(text)?),
            None => None,
        };
        if outcome == Some(Outcome::Ok) {
            last_ok = Some(id.clone());
        }
        attempts.push(AttemptView {
            id,
            number: attempt.get("number"),
            agent_id: attempt.get("agent_id"),
            started_at: attempt.get("started_at"),
            ended_at,
            outcome,
            detail: attempt.get("detail"),
            requests,
            tokens,
        });
    }

    let mut result = String::new();
    if let Some(last_ok) = &last_ok {
        let path = settings
            .artifacts()
            .join(&job_id)
            .join(task_id)
            .join(last_ok)
            .join("result.md");
        result = _read_text(&path);
    }

    let validation_row = db.one(
        "SELECT report FROM validations WHERE task_id = ? ORDER BY created_at DESC, id DESC LIMIT 1",
        &[&task_id],
    )?;
    let report = match validation_row {
        Some(row) => Some(parse_report(&row.get::<String>("report"))?),
        None => None,
    };
    let mut patch = String::new();
    if let Some(report) = &report {
        if let Some(patch_file) =
            _artifact_file(report.patch_path.as_deref(), &settings.artifacts())
        {
            patch = _read_text(&patch_file);
        }
    }

    let message_rows = db.all(
        "SELECT * FROM messages WHERE task_id = ? ORDER BY created_at, id",
        &[&task_id],
    )?;
    let mut messages = Vec::with_capacity(message_rows.len());
    for message in &message_rows {
        messages.push(_message_view(message)?);
    }
    Ok(TaskDetail {
        specification: contract.specification.clone(),
        permitted_paths: contract.permitted_paths.clone(),
        checks: contract
            .validation
            .iter()
            .map(|command| command.run.clone())
            .collect(),
        acceptance_criteria: contract.acceptance_criteria.clone(),
        risk: contract.risk.to_string(),
        data_policy: contract.data_policy.to_string(),
        attempts,
        validation: report.as_ref().map(|report| report.summary(None)),
        validation_passed: report.as_ref().map(|report| report.passed),
        result,
        patch,
        messages,
        task,
    })
}
