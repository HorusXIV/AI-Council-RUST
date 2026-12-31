//! Takes over an office database and workspace created by the Python reference implementation.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use ai_council::db::{Database, SCHEMA_VERSION};
use ai_council::orchestrator::store::TaskStore;
use rusqlite::{params, Connection};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_ai-council");

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/takeover")
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create folder");
    for entry in fs::read_dir(from).expect("read folder") {
        let entry = entry.expect("entry");
        let name = entry.file_name();
        if name == "local.toml" {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type().expect("file type").is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

fn clear_git_environment(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
}

fn git_output(
    folder: &Path,
    args: &[&str],
    gitconfig: &Path,
    envs: &[(&str, &str)],
) -> std::process::Output {
    let mut command = Command::new("git");
    clear_git_environment(&mut command);
    command
        .args(args)
        .current_dir(folder)
        .env("GIT_CONFIG_GLOBAL", gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for (name, value) in envs {
        command.env(name, value);
    }
    command.output().expect("run git")
}

fn git(folder: &Path, args: &[&str], gitconfig: &Path, envs: &[(&str, &str)]) -> String {
    let output = git_output(folder, args, gitconfig, envs);
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit_env(date: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![
        ("GIT_AUTHOR_NAME", "Lea"),
        ("GIT_AUTHOR_EMAIL", "lea@example.org"),
        ("GIT_COMMITTER_NAME", "Lea"),
        ("GIT_COMMITTER_EMAIL", "lea@example.org"),
        ("GIT_AUTHOR_DATE", date),
        ("GIT_COMMITTER_DATE", date),
    ]
}

fn recreate_repositories(
    folder: &Path,
    root: &Path,
    gitconfig: &Path,
    facts: &Value,
) -> (PathBuf, String, String) {
    let base = fixture().join("repo");
    let result = fixture().join("result");
    let source = folder.join("source-repo");
    copy_folder(&base, &source);

    git(&source, &["init", "-qb", "main"], gitconfig, &[]);
    git(&source, &["add", "-A"], gitconfig, &[]);
    git(
        &source,
        &["commit", "-qm", "Initial commit"],
        gitconfig,
        &commit_env("2026-12-18T10:00:00+0000"),
    );
    let base_commit = git(&source, &["rev-parse", "HEAD"], gitconfig, &[]);
    assert_eq!(
        base_commit,
        facts["base_commit"].as_str().expect("base commit fact")
    );

    let job = facts["finished_job"].as_str().expect("finished job fact");
    let worktrees = root.join(".worktrees");
    let job_folder = worktrees.join(job);
    fs::create_dir_all(&job_folder).expect("create workspace folder");
    let repo = job_folder.join("repo.git");
    let source_text = source.to_str().expect("source path").to_string();
    let repo_text = repo.to_str().expect("workspace path").to_string();
    git(
        &worktrees,
        &[
            "clone",
            "--quiet",
            "--bare",
            "--no-hardlinks",
            "--",
            &source_text,
            &repo_text,
        ],
        gitconfig,
        &[],
    );
    git(
        &worktrees,
        &["--git-dir", &repo_text, "remote", "remove", "origin"],
        gitconfig,
        &[],
    );
    git(
        &worktrees,
        &["--git-dir", &repo_text, "config", "user.name", "Lea"],
        gitconfig,
        &[],
    );
    git(
        &worktrees,
        &["--git-dir", &repo_text, "config", "user.email", "lea@example.org"],
        gitconfig,
        &[],
    );

    let integration = job_folder.join("integration");
    let integration_text = integration.to_str().expect("integration path").to_string();
    let branch = format!("council/{job}/integration");
    git(
        &worktrees,
        &[
            "--git-dir",
            &repo_text,
            "worktree",
            "add",
            "--quiet",
            "-b",
            &branch,
            &integration_text,
            "HEAD",
        ],
        gitconfig,
        &[],
    );
    copy_folder(&result, &integration);
    git(&integration, &["add", "-A"], gitconfig, &[]);
    git(
        &integration,
        &["commit", "-qm", "feat: add release checklist command"],
        gitconfig,
        &commit_env("2026-12-18T12:20:00+0000"),
    );
    let result_commit = git(&integration, &["rev-parse", "HEAD"], gitconfig, &[]);
    assert_eq!(
        result_commit,
        facts["result_commit"].as_str().expect("result commit fact")
    );
    assert_eq!(
        git(
            &worktrees,
            &[
                "--git-dir",
                &repo_text,
                "rev-parse",
                &format!("refs/heads/{branch}"),
            ],
            gitconfig,
            &[]
        ),
        result_commit
    );
    (source, base_commit, result_commit)
}

fn load_office(root: &Path, source: &Path, base_commit: &str) {
    let db_path = root.join("state/council.db");
    fs::create_dir_all(db_path.parent().expect("state folder")).expect("create state folder");
    let sql = fs::read_to_string(fixture().join("office.sql")).expect("read office dump");
    let conn = Connection::open(&db_path).expect("open office database");
    conn.execute_batch(&sql).expect("load office dump");
    conn.execute(
        "UPDATE jobs SET source_repo = ?1, base_commit = ?2",
        params![source.to_str().expect("source path"), base_commit],
    )
    .expect("point jobs at recreated source");
}

fn schema_snapshot(conn: &Connection) -> (i64, Vec<(String, String, String, i64, String)>) {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("read user_version");
    let mut statement = conn
        .prepare(
            "SELECT type, name, tbl_name, rootpage, coalesce(sql, '') FROM sqlite_master \
             ORDER BY type, name",
        )
        .expect("prepare schema query");
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .expect("query schema")
        .map(|row| row.expect("schema row"))
        .collect();
    (version, rows)
}

fn is_border(ch: char) -> bool {
    ('\u{2500}'..='\u{257f}').contains(&ch)
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_whitespace() && !is_border(*ch))
        .collect()
}

/// Joins the wrapped fragments of every table cell and keeps the cells of one row together,
/// separated from other rows, so facts can tie values from the same row without layout noise.
fn flatten_tables(text: &str) -> String {
    fn flush(cells: &mut Vec<String>, out: &mut String) {
        let row = cells
            .iter()
            .filter(|cell| !cell.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        if !row.is_empty() {
            out.push_str(&row);
            out.push('\u{1e}');
        }
        cells.clear();
    }

    let mut out = String::new();
    let mut cells: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let starts_row = trimmed
            .chars()
            .next()
            .is_some_and(|ch| matches!(ch, '│' | '┃' | '┆'));
        if starts_row {
            let segments: Vec<String> = trimmed
                .split(|ch| matches!(ch, '│' | '┃' | '┆'))
                .skip(1)
                .collect::<Vec<_>>()
                .split_last()
                .map(|(_, inner)| inner.iter().map(|part| part.trim().to_string()).collect())
                .unwrap_or_default();
            if cells.len() < segments.len() {
                cells.resize(segments.len(), String::new());
            }
            for (index, segment) in segments.into_iter().enumerate() {
                cells[index].push_str(&segment);
            }
        } else {
            flush(&mut cells, &mut out);
            out.push_str(line);
            out.push('\n');
        }
    }
    flush(&mut cells, &mut out);
    out
}

fn normalize(text: &str) -> String {
    compact(&flatten_tables(text))
}

struct CliRun {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_cli(root: &Path, gitconfig: &Path, args: &[String]) -> CliRun {
    let mut command = Command::new(BIN);
    clear_git_environment(&mut command);
    let output = command
        .args(args)
        .env("AI_COUNCIL_ROOT", root)
        .env("GIT_CONFIG_GLOBAL", gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("NO_COLOR", "1")
        .env("COLUMNS", "200")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run ai-council");
    CliRun {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("string fact").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn check_command(key: &str, output: &str, spec: &Value) {
    let text = normalize(output);
    for fact in strings(spec.get("contains")) {
        assert!(
            text.contains(&normalize(&fact)),
            "{key}: missing fact {fact:?}\n--- output ---\n{output}"
        );
    }
    for fact in strings(spec.get("absent")) {
        assert!(
            !text.contains(&normalize(&fact)),
            "{key}: unexpected fact {fact:?}\n--- output ---\n{output}"
        );
    }
    let order = strings(spec.get("order"));
    let positions: Vec<usize> = order
        .iter()
        .map(|fact| {
            text.find(&normalize(fact))
                .unwrap_or_else(|| panic!("{key}: missing order fact {fact:?}\n--- output ---\n{output}"))
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] <= pair[1]),
        "{key}: facts out of order: {:?}\n--- output ---\n{output}",
        order
            .iter()
            .zip(positions)
            .collect::<Vec<_>>()
    );
    if let Some(counts) = spec.get("counts").and_then(Value::as_array) {
        let needle = normalize(counts[0].as_str().expect("count needle"));
        let expected = counts[1].as_u64().expect("count number") as usize;
        assert_eq!(
            text.matches(&needle).count(),
            expected,
            "{key}: count of {:?}\n--- output ---\n{output}",
            counts[0]
        );
    }
}

#[test]
fn takes_over_the_python_reference_office() {
    let facts: Value = serde_json::from_str(
        &fs::read_to_string(fixture().join("facts.json")).expect("read facts"),
    )
    .expect("parse facts");
    let folder = tempfile::tempdir().expect("create temporary folder");
    let root = folder.path().join("root");
    let real = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for name in ["config", "agents"] {
        copy_folder(&real.join(name), &root.join(name));
    }
    fs::write(
        root.join("config/local.toml"),
        format!(
            "slice = \"aitakeover-{}.slice\"\n",
            std::process::id()
        ),
    )
    .expect("write local config");
    copy_folder(&fixture().join("artifacts"), &root.join("artifacts"));
    let gitconfig = common::base::write_gitconfig(folder.path());

    let (source, base_commit, _result_commit) =
        recreate_repositories(folder.path(), &root, &gitconfig, &facts);
    load_office(&root, &source, &base_commit);

    let db_path = root.join("state/council.db");
    let original = {
        let conn = Connection::open(&db_path).expect("open database for schema snapshot");
        let snapshot = schema_snapshot(&conn);
        assert_eq!(snapshot.0, 7, "fixture schema version");
        snapshot
    };

    let commands = facts["commands"].as_object().expect("command facts");
    for (key, spec) in commands {
        let args = strings(spec.get("args"));
        let run = run_cli(&root, &gitconfig, &args);
        assert_eq!(
            run.code, 0,
            "{key}: ai-council {:?} failed: {}\n{}",
            args, run.stderr, run.stdout
        );
        check_command(key, &run.stdout, spec);
    }

    let migrated = {
        let conn = Connection::open(&db_path).expect("open migrated database for schema snapshot");
        let snapshot = schema_snapshot(&conn);
        assert_eq!(snapshot.0, SCHEMA_VERSION, "migrated schema version");
        for row in &original.1 {
            assert!(
                snapshot.1.contains(row),
                "original schema object was changed: {row:?}"
            );
        }
        let added: Vec<(String, String, String, String)> = snapshot
            .1
            .iter()
            .filter(|row| !original.1.contains(row))
            .map(|row| (row.0.clone(), row.1.clone(), row.2.clone(), row.4.clone()))
            .collect();
        assert_eq!(
            added,
            vec![
                (
                    "index".to_string(),
                    "milestones_parent".to_string(),
                    "milestones".to_string(),
                    "CREATE INDEX milestones_parent ON milestones(parent_job_id)".to_string(),
                ),
                (
                    "index".to_string(),
                    "sqlite_autoindex_milestones_1".to_string(),
                    "milestones".to_string(),
                    String::new(),
                ),
                (
                    "index".to_string(),
                    "sqlite_autoindex_milestones_2".to_string(),
                    "milestones".to_string(),
                    String::new(),
                ),
                (
                    "table".to_string(),
                    "milestones".to_string(),
                    "milestones".to_string(),
                    concat!(
                        "CREATE TABLE milestones (\n",
                        "  id TEXT PRIMARY KEY,\n",
                        "  parent_job_id TEXT NOT NULL REFERENCES jobs(id),\n",
                        "  key TEXT NOT NULL,\n",
                        "  title TEXT NOT NULL,\n",
                        "  specification TEXT NOT NULL,\n",
                        "  contract TEXT NOT NULL,\n",
                        "  depends_on TEXT NOT NULL,\n",
                        "  child_job_id TEXT REFERENCES jobs(id),\n",
                        "  state TEXT NOT NULL,\n",
                        "  reason TEXT NOT NULL DEFAULT '',\n",
                        "  created_at REAL NOT NULL,\n",
                        "  updated_at REAL NOT NULL,\n",
                        "  UNIQUE(parent_job_id, key)\n",
                        ") STRICT",
                    )
                    .to_string(),
                ),
            ],
            "the migration added unexpected schema objects"
        );
        snapshot
    };

    let owner = facts["post"]["recovery"]["owner"]
        .as_str()
        .expect("recovery owner");
    let planned = facts["post"]["recovery"]["planned"]
        .as_bool()
        .expect("planned flag");
    {
        let db = Rc::new(Database::open(&db_path).expect("open database"));
        let store = TaskStore::new(Rc::clone(&db));
        let recovered = store.recover(owner, planned).expect("recover old lease");
        assert_eq!(recovered, strings(facts["post"]["recovery"].get("recovered")));
        let task_id = facts["old_lease_task"].as_str().expect("old lease task");
        let task = store.get(task_id).expect("recovered task");
        assert_eq!(
            task.state.as_str(),
            facts["post"]["recovery"]["state"].as_str().expect("state")
        );
        assert_eq!(
            task.reason,
            facts["post"]["recovery"]["reason"]
                .as_str()
                .expect("reason")
        );
        assert_eq!(
            task.interruptions,
            facts["post"]["recovery"]["interruptions"]
                .as_i64()
                .expect("interruptions")
        );
        let attempt_id = facts["post"]["recovery"]["attempt_id"]
            .as_str()
            .expect("attempt id");
        let row = db
            .one(
                "SELECT outcome FROM attempts WHERE id = ?",
                &[&attempt_id],
            )
            .expect("query attempt")
            .expect("attempt row");
        assert_eq!(
            row.get::<Option<String>>("outcome").as_deref(),
            facts["post"]["recovery"]["attempt_outcome"].as_str()
        );
    }

    let retry = &facts["post"]["retry"];
    let retry_task = retry["task"].as_str().expect("retry task");
    let run = run_cli(
        &root,
        &gitconfig,
        &["retry".to_string(), retry_task.to_string()],
    );
    assert_eq!(run.code, 0, "retry failed: {}\n{}", run.stderr, run.stdout);
    assert!(
        compact(&run.stdout).contains(&compact(retry["output"].as_str().expect("retry output"))),
        "retry output: {}",
        run.stdout
    );
    {
        let conn = Connection::open(&db_path).expect("open database after retry");
        let row: (String, String, i64, i64, i64) = conn
            .query_row(
                "SELECT state, reason, attempts, spent_before, interruptions \
                 FROM tasks WHERE id = ?1",
                params![retry_task],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .expect("read retried task");
        assert_eq!(row.0, retry["state"].as_str().expect("retry state"));
        assert_eq!(row.1, retry["reason"].as_str().expect("retry reason"));
        assert_eq!(row.2, retry["attempts"].as_i64().expect("retry attempts"));
        assert_eq!(
            row.3,
            retry["spent_before"].as_i64().expect("retry spent_before")
        );
        assert_eq!(
            row.4,
            retry["interruptions"]
                .as_i64()
                .expect("retry interruptions")
        );
    }

    let deliver = &facts["post"]["deliver"];
    let job = deliver["job"].as_str().expect("deliver job");
    let run = run_cli(
        &root,
        &gitconfig,
        &["deliver".to_string(), job.to_string()],
    );
    assert_eq!(run.code, 0, "deliver failed: {}\n{}", run.stderr, run.stdout);
    let delivered_text = compact(&run.stdout);
    assert!(
        delivered_text.contains(&compact(
            deliver["output_prefix"].as_str().expect("delivery prefix")
        )),
        "delivery output: {}",
        run.stdout
    );
    assert!(
        delivered_text.contains(&compact(
            deliver["artifact_suffix"].as_str().expect("artifact suffix")
        )),
        "delivery output: {}",
        run.stdout
    );
    let artifact = root.join("artifacts").join(job).join("pull-request.md");
    assert_eq!(
        fs::read_to_string(&artifact).expect("read pull request text"),
        deliver["markdown"].as_str().expect("delivery markdown")
    );
    let branch = deliver["branch"].as_str().expect("delivery branch");
    assert_eq!(
        git(
            &source,
            &["rev-parse", &format!("refs/heads/{branch}")],
            &gitconfig,
            &[]
        ),
        facts["result_commit"].as_str().expect("result commit")
    );

    let conn = Connection::open(&db_path).expect("open database after delivery");
    let delivered: i64 = conn
        .query_row(
            "SELECT count(*) FROM events WHERE job_id = ?1 AND kind = 'job.delivered' \
             AND json_extract(data, '$.branch') = ?2",
            params![job, branch],
            |row| row.get(0),
        )
        .expect("query delivered event");
    assert_eq!(delivered, 1);
    assert_eq!(schema_snapshot(&conn), migrated);
}
