//! Python module: `db.py`.
//!
//! SQLite access: one schema, WAL mode, explicit write transactions.

use std::ops::Index;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use rusqlite::types::{FromSql, FromSqlError, ToSql, Value, ValueRef};
use rusqlite::Connection;

use crate::compat;
use crate::models::now;

pub const SCHEMA_VERSION: i64 = 8;

pub const SCHEMA: &str = r#"
CREATE TABLE jobs (
  id TEXT PRIMARY KEY, project TEXT NOT NULL, objective TEXT NOT NULL, mode TEXT NOT NULL,
  source_repo TEXT NOT NULL, base_commit TEXT NOT NULL DEFAULT '', data_policy TEXT NOT NULL,
  fhnw_eligible INTEGER NOT NULL, tools TEXT NOT NULL DEFAULT '[]', state TEXT NOT NULL,
  deadline REAL, created_at REAL NOT NULL
) STRICT;
CREATE TABLE tasks (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(id), parent_id TEXT REFERENCES tasks(id),
  depth INTEGER NOT NULL DEFAULT 0, contract TEXT NOT NULL, state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
  priority INTEGER NOT NULL DEFAULT 0, agent_id TEXT, attempts INTEGER NOT NULL DEFAULT 0,
  interruptions INTEGER NOT NULL DEFAULT 0, not_before REAL NOT NULL DEFAULT 0,
  lease_owner TEXT, lease_expires REAL, "commit" TEXT, dedupe_key TEXT UNIQUE,
  created_at REAL NOT NULL, updated_at REAL NOT NULL
) STRICT;
CREATE INDEX tasks_state ON tasks(state, priority DESC, created_at);
CREATE INDEX tasks_job ON tasks(job_id);
CREATE TABLE task_deps (
  task_id TEXT NOT NULL REFERENCES tasks(id), depends_on TEXT NOT NULL REFERENCES tasks(id),
  PRIMARY KEY (task_id, depends_on)
) STRICT;
CREATE TABLE attempts (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), number INTEGER NOT NULL,
  agent_id TEXT NOT NULL, provider TEXT NOT NULL, started_at REAL NOT NULL, ended_at REAL,
  outcome TEXT, detail TEXT NOT NULL DEFAULT '', requests INTEGER NOT NULL DEFAULT 0,
  input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
  UNIQUE (task_id, number)
) STRICT;
CREATE TABLE validations (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), attempt_id TEXT NOT NULL,
  passed INTEGER NOT NULL, fingerprint TEXT NOT NULL, report TEXT NOT NULL, created_at REAL NOT NULL
) STRICT;
CREATE TABLE messages (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(id), task_id TEXT NOT NULL REFERENCES tasks(id),
  thread_id TEXT NOT NULL, reply_to TEXT REFERENCES messages(id), sender TEXT NOT NULL, recipient TEXT NOT NULL,
  type TEXT NOT NULL, body TEXT NOT NULL, evidence TEXT NOT NULL, refs TEXT NOT NULL, urgent INTEGER NOT NULL,
  data_policy TEXT NOT NULL, created_at REAL NOT NULL, read_at REAL, acked_at REAL, dedupe_key TEXT UNIQUE
) STRICT;
CREATE INDEX messages_inbox ON messages(recipient, read_at);
CREATE INDEX messages_task ON messages(task_id, created_at);
CREATE TABLE waits (
  task_id TEXT PRIMARY KEY REFERENCES tasks(id), agent_id TEXT NOT NULL,
  on_agent TEXT, message_id TEXT REFERENCES messages(id), on_task TEXT REFERENCES tasks(id),
  created_at REAL NOT NULL, expires_at REAL NOT NULL,
  CHECK ((on_agent IS NOT NULL AND message_id IS NOT NULL) <> (on_task IS NOT NULL))
) STRICT;
CREATE TABLE decisions (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(id), task_id TEXT REFERENCES tasks(id),
  author TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, data_policy TEXT NOT NULL,
  supersedes TEXT REFERENCES decisions(id), created_at REAL NOT NULL
) STRICT;
CREATE TABLE sessions (
  agent_id TEXT NOT NULL, task_id TEXT NOT NULL REFERENCES tasks(id), provider TEXT NOT NULL,
  session_id TEXT NOT NULL, updated_at REAL NOT NULL, PRIMARY KEY (agent_id, task_id)
) STRICT;
CREATE TABLE providers (
  name TEXT PRIMARY KEY, paused INTEGER NOT NULL DEFAULT 0, down_until REAL NOT NULL DEFAULT 0,
  failures INTEGER NOT NULL DEFAULT 0, reset_known INTEGER NOT NULL DEFAULT 0,
  detail TEXT NOT NULL DEFAULT '', updated_at REAL NOT NULL
) STRICT;
CREATE TABLE flags (name TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at REAL NOT NULL) STRICT;
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, at REAL NOT NULL, kind TEXT NOT NULL, job_id TEXT, task_id TEXT,
  agent_id TEXT, data TEXT NOT NULL
) STRICT;
CREATE INDEX events_job ON events(job_id, seq);
"#;

/// What each version added to the one before. A new database gets SCHEMA and then all of these.
pub const MIGRATIONS: &[(i64, &str)] = &[
    (
        2,
        r#"
CREATE TABLE answers (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, at REAL NOT NULL, provider TEXT NOT NULL, attempt_id TEXT NOT NULL,
  seconds REAL NOT NULL, first_token REAL NOT NULL, speed REAL,
  in_flight INTEGER NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL
) STRICT;
CREATE INDEX answers_at ON answers(at);
CREATE INDEX answers_attempt ON answers(attempt_id);
CREATE TABLE gauges (
  provider TEXT PRIMARY KEY, "limit" INTEGER NOT NULL, in_flight INTEGER NOT NULL, waiting INTEGER NOT NULL,
  speed REAL, normal_speed REAL, updated_at REAL NOT NULL
) STRICT;
"#,
    ),
    (
        3,
        r#"
CREATE TABLE allowances (
  provider TEXT NOT NULL, name TEXT NOT NULL, used REAL NOT NULL, resets_at REAL, updated_at REAL NOT NULL,
  PRIMARY KEY (provider, name)
) STRICT;
"#,
    ),
    (
        4,
        r#"
ALTER TABLE jobs ADD COLUMN github INTEGER NOT NULL DEFAULT 0;
"#,
    ),
    (
        5,
        r#"
ALTER TABLE jobs ADD COLUMN copilot INTEGER NOT NULL DEFAULT 0;
CREATE TABLE pull_requests (
  job_id TEXT PRIMARY KEY REFERENCES jobs(id), repository TEXT NOT NULL, base TEXT NOT NULL,
  branch TEXT NOT NULL, head TEXT NOT NULL, number INTEGER, url TEXT NOT NULL, title TEXT NOT NULL,
  state TEXT NOT NULL, note TEXT NOT NULL, since REAL NOT NULL, next_look REAL NOT NULL, failures INTEGER NOT NULL,
  task_id TEXT REFERENCES tasks(id), asked REAL NOT NULL, review TEXT NOT NULL, judged TEXT NOT NULL,
  rounds INTEGER NOT NULL, again INTEGER NOT NULL
) STRICT;
"#,
    ),
    (
        6,
        r#"
ALTER TABLE tasks ADD COLUMN spent_before INTEGER NOT NULL DEFAULT 0;
"#,
    ),
    (
        7,
        // number 5 got this column only after some databases had been through it
        r#"
ALTER TABLE pull_requests ADD COLUMN asked REAL NOT NULL DEFAULT 0;
"#,
    ),
    (
        8,
        r#"
CREATE TABLE IF NOT EXISTS milestones (
  id TEXT PRIMARY KEY,
  parent_job_id TEXT NOT NULL REFERENCES jobs(id),
  key TEXT NOT NULL,
  title TEXT NOT NULL,
  specification TEXT NOT NULL,
  contract TEXT NOT NULL,
  depends_on TEXT NOT NULL,
  child_job_id TEXT REFERENCES jobs(id),
  state TEXT NOT NULL,
  reason TEXT NOT NULL DEFAULT '',
  created_at REAL NOT NULL,
  updated_at REAL NOT NULL,
  UNIQUE(parent_job_id, key)
) STRICT;
CREATE INDEX IF NOT EXISTS milestones_parent ON milestones(parent_job_id);
"#,
    ),
];

static ADDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*ALTER TABLE (\w+) ADD COLUMN (\w+)").expect("valid regex"));

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    FromSql(#[from] FromSqlError),
    #[error("{path} was written by a newer AI-Council (schema {version})")]
    NewerSchema { path: String, version: i64 },
}

/// A row that owns its values, so it can outlive the statement that made it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    columns: Vec<String>,
    values: Vec<Value>,
}

/// Columns can be looked up by name or by position.
pub trait RowIndex: std::fmt::Debug {
    fn find(&self, columns: &[String]) -> Option<usize>;
}

impl RowIndex for &str {
    fn find(&self, columns: &[String]) -> Option<usize> {
        columns.iter().position(|column| column == self)
    }
}

impl RowIndex for &String {
    fn find(&self, columns: &[String]) -> Option<usize> {
        columns.iter().position(|column| column == *self)
    }
}

impl RowIndex for usize {
    fn find(&self, columns: &[String]) -> Option<usize> {
        (*self < columns.len()).then_some(*self)
    }
}

impl Row {
    fn from_sql(columns: &[String], row: &rusqlite::Row<'_>) -> Result<Self, rusqlite::Error> {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            values.push(Value::from(row.get_ref(index)?));
        }
        Ok(Row {
            columns: columns.to_vec(),
            values,
        })
    }

    pub fn get<T: FromSql>(&self, column: impl RowIndex) -> T {
        let index = column
            .find(&self.columns)
            .unwrap_or_else(|| panic!("row has no column at {column:?}"));
        let value = ValueRef::from(&self.values[index]);
        T::column_result(value).unwrap_or_else(|error| {
            panic!(
                "column {} cannot be read as {}: {error}",
                self.columns[index],
                std::any::type_name::<T>()
            )
        })
    }

    pub fn get_at<T: FromSql>(&self, index: usize) -> T {
        let value = ValueRef::from(
            self.values
                .get(index)
                .unwrap_or_else(|| panic!("row has no column at index {index}")),
        );
        T::column_result(value)
            .unwrap_or_else(|error| panic!("column {index} cannot be read: {error}"))
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn value_at(&self, index: usize) -> Option<&Value> {
        self.values.get(index)
    }
}

impl Index<usize> for Row {
    type Output = Value;

    fn index(&self, index: usize) -> &Self::Output {
        &self.values[index]
    }
}

impl Index<&str> for Row {
    type Output = Value;

    fn index(&self, column: &str) -> &Self::Output {
        match RowIndex::find(&column, &self.columns) {
            Some(index) => &self.values[index],
            None => panic!("row has no column named {column:?}"),
        }
    }
}

/// The job, task and agent an event belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventAt {
    pub job: Option<String>,
    pub task: Option<String>,
    pub agent: Option<String>,
}

/// One connection. Use one instance per thread or process; writers queue on SQLite's own lock.
pub struct Database {
    pub path: String,
    conn: Connection,
}

struct TxGuard<'a> {
    db: &'a Database,
    done: bool,
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.db.execute("ROLLBACK", &[]);
        }
    }
}

impl Database {
    pub fn open(path: &Path) -> Result<Database, DbError> {
        let database = Database {
            path: path.to_string_lossy().into_owned(),
            conn: Connection::open(path)?,
        };
        database.conn.busy_timeout(Duration::from_secs(15))?;
        database
            .conn
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        database.migrate()?;
        Ok(database)
    }

    fn migrate(&self) -> Result<(), DbError> {
        let version: i64 = self.conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == SCHEMA_VERSION {
            return Ok(()); // without waiting for the write lock
        }
        let path = self.path.clone();
        self.tx(|| -> Result<(), DbError> {
            let version: i64 = self
                .conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if version > SCHEMA_VERSION {
                return Err(DbError::NewerSchema {
                    path: path.clone(),
                    version,
                });
            }
            let mut steps: Vec<&str> = Vec::new();
            if version == 0 {
                steps.push(SCHEMA);
            }
            for (number, sql) in MIGRATIONS {
                if *number > version {
                    steps.push(sql);
                }
            }
            let joined = steps.join(";\n");
            for statement in joined.split(";\n") {
                if statement.trim().is_empty() {
                    continue;
                }
                let skip = match ADDS.captures(statement) {
                    Some(adds) => {
                        let table = adds.get(1).expect("table").as_str();
                        let column = adds.get(2).expect("column").as_str();
                        self.has_column(table, column)?
                    }
                    None => false,
                };
                if !skip {
                    self.execute(statement, &[])?;
                }
            }
            if !steps.is_empty() {
                self.execute(&format!("PRAGMA user_version = {SCHEMA_VERSION}"), &[])?;
            }
            Ok(())
        })
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool, DbError> {
        Ok(self
            .value::<i64>(
                "SELECT 1 FROM pragma_table_info(?) WHERE name = ?",
                &[&table, &column],
            )?
            .is_some())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// A write transaction. Nested use joins the outer one, so repositories can be combined atomically.
    pub fn tx<T, E: From<DbError>>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        if !self.conn.is_autocommit() {
            return f();
        }
        self.execute("BEGIN IMMEDIATE", &[]).map_err(E::from)?;
        let mut guard = TxGuard { db: self, done: false };
        match f() {
            Ok(value) => {
                self.execute("COMMIT", &[]).map_err(E::from)?;
                guard.done = true;
                Ok(value)
            }
            Err(error) => {
                let rollback = self.execute("ROLLBACK", &[]);
                guard.done = true;
                match rollback {
                    Ok(_) => Err(error),
                    Err(rollback_error) => Err(E::from(rollback_error)),
                }
            }
        }
    }

    fn query_rows(
        &self,
        sql: &str,
        params: &[&dyn ToSql],
        first_only: bool,
    ) -> Result<Vec<Row>, DbError> {
        let mut statement = self.conn.prepare(sql)?;
        let columns: Vec<String> = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut rows = statement.query(rusqlite::params_from_iter(params.iter().copied()))?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            result.push(Row::from_sql(&columns, row)?);
            if first_only {
                break;
            }
        }
        Ok(result)
    }

    pub fn all(&self, sql: &str, params: &[&dyn ToSql]) -> Result<Vec<Row>, DbError> {
        self.query_rows(sql, params, false)
    }

    pub fn one(&self, sql: &str, params: &[&dyn ToSql]) -> Result<Option<Row>, DbError> {
        Ok(self.query_rows(sql, params, true)?.into_iter().next())
    }

    pub fn value<T: FromSql>(
        &self,
        sql: &str,
        params: &[&dyn ToSql],
    ) -> Result<Option<T>, DbError> {
        let Some(row) = self.one(sql, params)? else {
            return Ok(None);
        };
        let Some(value) = row.value_at(0) else {
            return Ok(None);
        };
        if matches!(value, Value::Null) {
            return Ok(None);
        }
        let converted = T::column_result(ValueRef::from(value))?;
        Ok(Some(converted))
    }

    pub fn execute(&self, sql: &str, params: &[&dyn ToSql]) -> Result<usize, DbError> {
        Ok(self
            .conn
            .execute(sql, rusqlite::params_from_iter(params.iter().copied()))?)
    }

    pub fn insert(&self, table: &str, values: &[(&str, &dyn ToSql)]) -> Result<(), DbError> {
        let cols = values
            .iter()
            .map(|(column, _)| format!("\"{column}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let marks = vec!["?"; values.len()].join(", ");
        let sql = format!("INSERT INTO {table} ({cols}) VALUES ({marks})");
        let params: Vec<&dyn ToSql> = values.iter().map(|(_, value)| *value).collect();
        self.execute(&sql, &params)?;
        Ok(())
    }

    pub fn event(
        &self,
        kind: &str,
        at: EventAt,
        data: serde_json::Value,
    ) -> Result<(), DbError> {
        let time = now();
        let data = compat::json_dumps(&data);
        self.insert(
            "events",
            &[
                ("at", &time),
                ("kind", &kind),
                ("job_id", &at.job),
                ("task_id", &at.task),
                ("agent_id", &at.agent),
                ("data", &data),
            ],
        )
    }

    pub fn flag(&self, name: &str) -> Result<Option<String>, DbError> {
        self.value("SELECT value FROM flags WHERE name = ?", &[&name])
    }

    pub fn set_flag(&self, name: &str, value: Option<&str>) -> Result<(), DbError> {
        self.tx(|| -> Result<(), DbError> {
            if let Some(value) = value {
                let time = now();
                self.execute(
                    "INSERT INTO flags VALUES (?, ?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    &[&name, &value, &time],
                )?;
            } else {
                self.execute("DELETE FROM flags WHERE name = ?", &[&name])?;
            }
            Ok(())
        })
    }

    pub fn close(self) -> Result<(), DbError> {
        self.conn
            .close()
            .map_err(|(_, error)| DbError::Sqlite(error))
    }
}
