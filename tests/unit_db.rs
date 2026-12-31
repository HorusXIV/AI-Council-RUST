use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};

use ai_council::db::{Database, DbError, EventAt, Row, MIGRATIONS, SCHEMA, SCHEMA_VERSION};
use rusqlite::types::Value;
use rusqlite::Connection;
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};

fn tables(database: &Database) -> Result<HashSet<String>, DbError> {
    Ok(database
        .all(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'index')",
            &[],
        )?
        .into_iter()
        .map(|row| row.get::<String>(0))
        .collect())
}

fn flag_rows(database: &Database) -> Result<Vec<(String, String, f64)>, DbError> {
    Ok(database
        .all("SELECT name, value, updated_at FROM flags ORDER BY name", &[])?
        .into_iter()
        .map(|row| {
            (
                row.get::<String>("name"),
                row.get::<String>("value"),
                row.get::<f64>("updated_at"),
            )
        })
        .collect())
}

fn user_tables(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let mut statement = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let names = statement.query_map([], |row| row.get::<_, String>(0))?;
    names.collect()
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>, rusqlite::Error> {
    let mut statement = conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
    let names = statement.query_map([table], |row| row.get::<_, String>(0))?;
    names.collect()
}

fn table_rows(
    conn: &Connection,
    table: &str,
    columns: &[String],
) -> Result<Vec<Vec<Value>>, rusqlite::Error> {
    let selected = columns
        .iter()
        .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {selected} FROM \"{}\"",
        table.replace('"', "\"\"")
    );
    let mut statement = conn.prepare(&sql)?;
    let mut rows = statement.query([])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            values.push(row.get::<_, Value>(index)?);
        }
        result.push(values);
    }
    result.sort_by_key(|row| format!("{row:?}"));
    Ok(result)
}

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("expected failure")]
    Fail,
}

#[test]
fn test_an_old_database_is_brought_up_to_date() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let old_path = folder.path().join("old.db");
    let old = Connection::open(&old_path)?;
    old.execute_batch(&format!("{SCHEMA}PRAGMA user_version = 1;"))?;
    old.execute("INSERT INTO flags VALUES ('paused', '1', 1)", [])?;
    old.close().map_err(|(_, error)| error)?;

    let upgraded = Database::open(&old_path)?;
    let new = Database::open(&folder.path().join("new.db"))?;

    assert_eq!(tables(&upgraded)?, tables(&new)?);
    assert_eq!(upgraded.flag("paused")?, Some("1".to_string()));
    for database in [&upgraded, &new] {
        assert_eq!(
            database.value::<i64>("PRAGMA user_version", &[])?,
            Some(SCHEMA_VERSION)
        );
    }
    assert_eq!(
        SCHEMA_VERSION,
        MIGRATIONS
            .iter()
            .map(|(number, _)| *number)
            .max()
            .expect("migrations")
    );
    Ok(())
}

#[test]
fn test_a_column_that_an_old_migration_got_later_is_added(
) -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let old_path = folder.path().join("old.db");
    let old = Database::open(&old_path)?;
    old.conn()
        .execute_batch("ALTER TABLE pull_requests DROP COLUMN asked; PRAGMA user_version = 6")?;
    old.close()?;

    let upgraded = Database::open(&old_path)?;
    let new = Database::open(&folder.path().join("new.db"))?;
    let columns: Vec<HashSet<(String, String, i64)>> = [&upgraded, &new]
        .into_iter()
        .map(|database| -> Result<_, DbError> {
            Ok(database
                .all("PRAGMA table_info(pull_requests)", &[])?
                .into_iter()
                .map(|row| {
                    (
                        row.get::<String>(1),
                        row.get::<String>(2),
                        row.get::<i64>(3),
                    )
                })
                .collect())
        })
        .collect::<Result<_, _>>()?;
    assert_eq!(columns[0], columns[1]);
    assert!(
        columns[0]
            .contains(&("asked".to_string(), "REAL".to_string(), 1))
    );
    Ok(())
}

#[test]
fn test_what_databases_have_been_through_never_changes() {
    let steps: Vec<&str> = std::iter::once(SCHEMA)
        .chain(
            (2..=6)
                .map(|number| MIGRATIONS.iter().find(|(n, _)| *n == number).expect("migration").1),
        )
        .collect();
    let digest = Sha256::digest(steps.join("\0").as_bytes());
    let hex = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(
        hex,
        "4cc13dd7ce893f8cd653379db5ffd1246b7be7c1661b8b4bf71507b9589e3626"
    );
}

#[test]
fn test_a_new_database_has_the_python_schema() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let database = Database::open(&folder.path().join("new.db"))?;
    let version = database
        .value::<i64>("PRAGMA user_version", &[])?
        .expect("user_version");
    let mut master = Vec::new();
    for row in database.all(
        "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name",
        &[],
    )? {
        master.push(json!({
            "type": row.get::<String>("type"),
            "name": row.get::<String>("name"),
            "tbl_name": row.get::<String>("tbl_name"),
            "sql": row.get::<Option<String>>("sql"),
        }));
    }
    let actual = json!({
        "user_version": version,
        "sqlite_master": master,
    });
    let text = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/db/schema.json"
    ))?;
    let expected: JsonValue = serde_json::from_str(&text)?;
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn test_every_older_version_is_migrated_without_loss() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let new = Database::open(&folder.path().join("new.db"))?;
    let new_tables = tables(&new)?;

    for version in 1..SCHEMA_VERSION {
        let path = folder.path().join(format!("old-{version}.db"));
        let old = Connection::open(&path)?;
        old.execute_batch(SCHEMA)?;
        for (number, sql) in MIGRATIONS {
            if *number <= version {
                if *number == 7 {
                    let has_asked: i64 = old.query_row(
                        "SELECT count(*) FROM pragma_table_info('pull_requests') WHERE name = 'asked'",
                        [],
                        |row| row.get(0),
                    )?;
                    if has_asked > 0 {
                        continue;
                    }
                }
                old.execute_batch(sql)?;
            }
        }
        old.execute("INSERT INTO flags VALUES ('paused', '1', 1)", [])?;
        old.execute(
            "INSERT INTO jobs (id, project, objective, mode, source_repo, data_policy, fhnw_eligible, state, created_at)
             VALUES ('j1', 'p', 'o', 'm', 'r', 'internal', 1, 'ACTIVE', 1.0)",
            [],
        )?;
        old.execute(
            "INSERT INTO tasks (id, job_id, contract, state, created_at, updated_at)
             VALUES ('t1', 'j1', '{}', 'PENDING', 1.0, 1.0)",
            [],
        )?;
        if version == 5 || version == 6 {
            old.execute_batch("ALTER TABLE pull_requests DROP COLUMN asked")?;
        }
        old.execute_batch(&format!("PRAGMA user_version = {version}"))?;
        old.close().map_err(|(_, error)| error)?;

        let upgraded = Database::open(&path)?;
        assert_eq!(tables(&upgraded)?, new_tables, "version {version}");
        assert_eq!(
            upgraded.value::<i64>("PRAGMA user_version", &[])?,
            Some(SCHEMA_VERSION),
            "version {version}"
        );
        assert_eq!(
            upgraded.flag("paused")?,
            Some("1".to_string()),
            "version {version}"
        );
        let job = upgraded
            .one("SELECT github, copilot FROM jobs WHERE id = ?", &[&"j1"])?
            .expect("job kept");
        assert_eq!(job.get::<i64>("github"), 0);
        assert_eq!(job.get::<i64>("copilot"), 0);
        let task = upgraded
            .one("SELECT spent_before FROM tasks WHERE id = ?", &[&"t1"])?
            .expect("task kept");
        assert_eq!(task.get::<i64>("spent_before"), 0);
        let asked = upgraded
            .one(
                "SELECT name, type, \"notnull\" FROM pragma_table_info('pull_requests') WHERE name = 'asked'",
                &[],
            )?
            .expect("asked column");
        assert_eq!(asked.get::<String>("type"), "REAL");
        assert_eq!(asked.get::<i64>("notnull"), 1);
        for (table, column, default) in [
            ("jobs", "github", "0"),
            ("jobs", "copilot", "0"),
            ("tasks", "spent_before", "0"),
            ("milestones", "reason", "''"),
        ] {
            let info = upgraded
                .one(
                    "SELECT dflt_value FROM pragma_table_info(?) WHERE name = ?",
                    &[&table, &column],
                )?
                .unwrap_or_else(|| panic!("version {version}: missing {table}.{column}"));
            assert_eq!(
                info.get::<Option<String>>("dflt_value").as_deref(),
                Some(default),
                "version {version}: default of {table}.{column}"
            );
        }
    }
    Ok(())
}

#[test]
fn opens_a_version_seven_database_and_keeps_its_rows() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("office.db");
    let sql = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/takeover/office.sql"
    ))?;
    let conn = Connection::open(&path)?;
    conn.execute_batch(&sql)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(version, 7, "fixture schema version");
    let mut before: BTreeMap<String, (Vec<String>, Vec<Vec<Value>>)> = BTreeMap::new();
    for table in user_tables(&conn)? {
        let columns = table_columns(&conn, &table)?;
        let rows = table_rows(&conn, &table, &columns)?;
        before.insert(table, (columns, rows));
    }
    conn.close().map_err(|(_, error)| error)?;

    let database = Database::open(&path)?;
    assert_eq!(
        database.value::<i64>("PRAGMA user_version", &[])?,
        Some(SCHEMA_VERSION)
    );
    for (table, (columns, rows)) in &before {
        let current = table_rows(database.conn(), table, columns)?;
        assert_eq!(&current, rows, "table {table}");
    }
    assert!(!before["jobs"].1.is_empty(), "jobs are not empty");
    assert!(!before["tasks"].1.is_empty(), "tasks are not empty");
    let names: HashSet<String> = user_tables(database.conn())?.into_iter().collect();
    assert!(names.contains("milestones"), "milestones table exists");
    assert_eq!(
        database.value::<i64>("SELECT count(*) FROM milestones", &[])?,
        Some(0)
    );
    assert!(
        database.all("PRAGMA foreign_key_check", &[])?.is_empty(),
        "foreign key check"
    );
    Ok(())
}

#[test]
fn test_a_newer_schema_gives_the_python_error() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("newer.db");
    let database = Database::open(&path)?;
    database
        .conn()
        .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1))?;
    database.close()?;
    let error = match Database::open(&path) {
        Ok(_) => panic!("newer schema opened"),
        Err(error) => error,
    };
    assert_eq!(
        error.to_string(),
        format!(
            "{} was written by a newer AI-Council (schema {})",
            path.display(),
            SCHEMA_VERSION + 1
        )
    );
    Ok(())
}

#[test]
fn test_nested_transactions_join_the_outer_one() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let database = Database::open(&folder.path().join("data.db"))?;

    let result: Result<(), TestError> = database.tx(|| {
        database.set_flag("outer", Some("1"))?;
        database.tx(|| -> Result<(), TestError> {
            database.set_flag("inner", Some("2"))?;
            Ok(())
        })?;
        Err(TestError::Fail)
    });
    assert!(matches!(result, Err(TestError::Fail)));
    assert_eq!(database.flag("outer")?, None);
    assert_eq!(database.flag("inner")?, None);

    database.tx(|| -> Result<(), DbError> {
        database.set_flag("outer", Some("1"))?;
        database.tx(|| -> Result<(), DbError> {
            database.set_flag("inner", Some("2"))?;
            Ok(())
        })?;
        Ok(())
    })?;
    assert_eq!(database.flag("outer")?, Some("1".to_string()));
    assert_eq!(database.flag("inner")?, Some("2".to_string()));
    Ok(())
}

#[test]
fn test_an_error_rolls_back_the_outer_transaction() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let database = Database::open(&folder.path().join("data.db"))?;
    database.set_flag("before", Some("1"))?;
    let result: Result<(), TestError> = database.tx(|| {
        database.set_flag("before", None)?;
        database.set_flag("after", Some("2"))?;
        Err(TestError::Fail)
    });
    assert!(matches!(result, Err(TestError::Fail)));
    assert_eq!(database.flag("before")?, Some("1".to_string()));
    assert_eq!(database.flag("after")?, None);
    Ok(())
}

#[test]
fn test_a_panic_rolls_back_and_leaves_the_database_usable(
) -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let database = Database::open(&folder.path().join("data.db"))?;
    database.set_flag("before", Some("1"))?;
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let _: Result<(), DbError> = database.tx(|| -> Result<(), DbError> {
            database.set_flag("before", None)?;
            database.set_flag("outer", Some("2"))?;
            database.tx(|| -> Result<(), DbError> {
                database.set_flag("inner", Some("3"))?;
                panic!("boom");
            })
        });
    }));
    assert!(panicked.is_err());
    assert_eq!(database.flag("before")?, Some("1".to_string()));
    assert_eq!(database.flag("outer")?, None);
    assert_eq!(database.flag("inner")?, None);
    database.set_flag("after", Some("4"))?;
    assert_eq!(database.flag("after")?, Some("4".to_string()));
    Ok(())
}

#[test]
fn test_rows_values_inserts_and_events() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let database = Database::open(&folder.path().join("data.db"))?;

    database.insert(
        "flags",
        &[
            ("name", &"alpha"),
            ("value", &"one"),
            ("updated_at", &1.0),
        ],
    )?;
    database.insert(
        "flags",
        &[
            ("name", &"beta"),
            ("value", &"two"),
            ("updated_at", &2.0),
        ],
    )?;

    let rows: Vec<Row> = database.all("SELECT name, value FROM flags ORDER BY name", &[])?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get::<String>("name"), "alpha");
    assert_eq!(rows[0].get::<String>(1), "one");
    assert_eq!(rows[1].get_at::<String>(0), "beta");
    assert_eq!(rows[1]["value"], Value::Text("two".to_string()));
    assert_eq!(rows[1][0], Value::Text("beta".to_string()));
    assert!(database
        .one("SELECT name FROM flags WHERE name = ?", &[&"missing"])?
        .is_none());

    let null_row = database
        .one("SELECT NULL AS absent, ? AS given", &[&"yes"])?
        .expect("row");
    assert_eq!(null_row.get::<Option<String>>("absent"), None);
    assert_eq!(null_row.get::<String>("given"), "yes");

    let changed = database.execute(
        "UPDATE flags SET value = ? WHERE name = ?",
        &[&"three", &"alpha"],
    )?;
    assert_eq!(changed, 1);
    assert_eq!(database.flag("alpha")?, Some("three".to_string()));

    database.set_flag("alpha", Some("four"))?;
    assert_eq!(database.flag("alpha")?, Some("four".to_string()));
    database.set_flag("alpha", None)?;
    assert_eq!(database.flag("alpha")?, None);

    assert_eq!(database.value::<i64>("SELECT 42", &[])?, Some(42));
    assert_eq!(database.value::<String>("SELECT NULL", &[])?, None);
    assert_eq!(
        database.value::<i64>("SELECT 1 WHERE 0", &[])?,
        None
    );
    assert_eq!(
        flag_rows(&database)?,
        vec![("beta".to_string(), "two".to_string(), 2.0)]
    );

    database.event(
        "job_created",
        EventAt {
            job: Some("j1".to_string()),
            task: None,
            agent: Some("a1".to_string()),
        },
        json!({"x": "é", "n": 1}),
    )?;
    let event = database
        .one(
            "SELECT kind, job_id, task_id, agent_id, data FROM events ORDER BY seq DESC LIMIT 1",
            &[],
        )?
        .expect("event");
    assert_eq!(event.get::<String>("kind"), "job_created");
    assert_eq!(event.get::<Option<String>>("job_id"), Some("j1".to_string()));
    assert_eq!(event.get::<Option<String>>("task_id"), None);
    assert_eq!(
        event.get::<Option<String>>("agent_id"),
        Some("a1".to_string())
    );
    assert_eq!(
        event.get::<String>("data"),
        r#"{"x": "\u00e9", "n": 1}"#
    );
    Ok(())
}
