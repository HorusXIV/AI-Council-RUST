//! Python module: `adapters/allowances.py`.
//!
//! What the premium subscriptions have left, as far as the providers' own programs tell it. Asking uses nothing up.
//!
//! Claude has no command for it; its allowance is only known from the calls that were made.

use std::fs;
use std::rc::Rc;
use std::time::Duration;

use rusqlite::ToSql;
use serde_json::{Map, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio_util::sync::CancellationToken;

use crate::adapters::formats::{
    complete_antigravity_allowances, complete_codex_allowances, Allowance,
};
use crate::adapters::written::{boxed as box_program, Program, ANTIGRAVITY, CLAUDE, CODEX};
use crate::compat;
use crate::config::Settings;
use crate::db::{Database, DbError};
use crate::models::{new_id, now};
use crate::security::sandbox;

pub const TIMEOUT: f64 = 30.0;
pub const FRESH: f64 = 3600.0; // how long a value counts if nobody knows when it is reset

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Unreadable(pub String);

#[derive(Clone)]
pub struct Allowances {
    pub db: Rc<Database>,
    pub now: Rc<dyn Fn() -> f64>,
}

impl Allowances {
    pub fn new(db: Rc<Database>) -> Self {
        Self {
            db,
            now: Rc::new(now),
        }
    }

    /// Same as [`Allowances::new`] with another clock, like patching `now` in the reference tests.
    pub fn with_clock(self, clock: impl Fn() -> f64 + 'static) -> Self {
        Self {
            now: Rc::new(clock),
            ..self
        }
    }

    /// What still holds: nothing whose reset has passed since.
    pub fn known(&self, provider: &str) -> Result<Vec<Allowance>, DbError> {
        let current = (self.now)();
        let params: [&dyn ToSql; 3] = [&provider, &FRESH, &current];
        let rows = self.db.all(
            "SELECT name, used, resets_at FROM allowances WHERE provider = ? AND coalesce(resets_at, updated_at + ?) > ? ORDER BY name",
            &params,
        )?;
        Ok(rows
            .iter()
            .map(|row| Allowance {
                name: row.get("name"),
                used: row.get("used"),
                resets_at: row.get("resets_at"),
            })
            .collect())
    }

    /// `complete`: there are no other allowances than these, so that what is known about others does not hold.
    pub fn save(
        &self,
        provider: &str,
        found: &[Allowance],
        complete: bool,
    ) -> Result<(), DbError> {
        self.db.tx(|| -> Result<(), DbError> {
            if complete {
                let params: [&dyn ToSql; 1] = [&provider];
                self.db
                    .execute("DELETE FROM allowances WHERE provider = ?", &params)?;
            }
            for allowance in found {
                let updated_at = (self.now)();
                let name = &allowance.name;
                let used = allowance.used;
                let resets_at = allowance.resets_at;
                let params: [&dyn ToSql; 5] =
                    [&provider, &name, &used, &resets_at, &updated_at];
                self.db.execute(
                    "INSERT OR REPLACE INTO allowances (provider, name, used, resets_at, updated_at) VALUES (?, ?, ?, ?, ?)",
                    &params,
                )?;
            }
            Ok(())
        })
    }
}

/// The command that starts a program in the same box as for a consultation, and the name of its unit. It owns the
/// temporary folder for as long as it lives.
pub struct Boxed {
    pub command: Vec<String>,
    pub unit: String,
    _folder: TempDir,
}

fn boxed_with_timeout(
    settings: &Settings,
    program: &Program,
    args: &[&str],
    timeout: f64,
) -> Result<Boxed, Unreadable> {
    let binary = program
        .find()
        .ok_or_else(|| Unreadable(format!("{} is not installed", program.name)))?;
    let login = settings.login(&program.name);
    if !program.logged_in(&login) {
        return Err(Unreadable(format!(
            "the office is not logged in; run `ai-council login {}`",
            program.name
        )));
    }
    let run_dir = settings.run_dir();
    fs::create_dir_all(&run_dir).map_err(|error| Unreadable(error.to_string()))?;
    let folder = tempfile::Builder::new()
        .tempdir_in(&run_dir)
        .map_err(|error| Unreadable(error.to_string()))?;
    fs::create_dir(folder.path().join("in")).map_err(|error| Unreadable(error.to_string()))?;
    let unit = format!("{}.scope", new_id("aic"));
    let mut command = sandbox::scope(&settings.sandbox, &unit, &settings.slice, timeout);
    command.extend(box_program(program, &binary, folder.path(), &login));
    command.push("/opt/program".to_string());
    command.extend(args.iter().map(|arg| (*arg).to_string()));
    Ok(Boxed {
        command,
        unit,
        _folder: folder,
    })
}

pub fn boxed(settings: &Settings, program: &Program, args: &[&str]) -> Result<Boxed, Unreadable> {
    boxed_with_timeout(settings, program, args, TIMEOUT)
}

fn raw_decode(output: &str) -> Result<Value, String> {
    let start = output
        .find('{')
        .ok_or_else(|| "substring not found".to_string())?;
    let mut stream = serde_json::Deserializer::from_str(&output[start..]).into_iter::<Value>();
    match stream.next() {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => Err(error.to_string()),
        None => Err("Expecting value".to_string()),
    }
}

pub async fn check_claude(settings: &Settings) -> Result<(), Unreadable> {
    check_claude_with_timeout(settings, TIMEOUT).await
}

pub async fn check_claude_with_timeout(
    settings: &Settings,
    timeout: f64,
) -> Result<(), Unreadable> {
    let boxed = boxed_with_timeout(settings, &CLAUDE, &["auth", "status", "--json"], timeout)?;
    let done = match sandbox::supervise(
        &boxed.command,
        &boxed.unit,
        timeout,
        1 << 20,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    {
        Ok(done) => done,
        Err(error) => {
            return Err(Unreadable(format!(
                "claude did not say how it is logged in: {error}"
            )));
        }
    };
    if done.exit_code != 0 || done.truncated {
        return Err(Unreadable(format!(
            "claude did not say how it is logged in: exit code {}",
            done.exit_code
        )));
    }
    let said = match raw_decode(&done.output) {
        Ok(Value::Object(said)) => said,
        Ok(_) => {
            return Err(Unreadable(
                "claude did not say how it is logged in: not an object".to_string(),
            ));
        }
        Err(error) => {
            return Err(Unreadable(format!(
                "claude did not say how it is logged in: {error}"
            )));
        }
    };
    let subscription = said.get("authMethod").and_then(Value::as_str) == Some("claude.ai")
        && said.get("apiProvider").and_then(Value::as_str) == Some("firstParty");
    if said.get("loggedIn") != Some(&Value::Bool(true)) || !subscription {
        return Err(Unreadable(
            "claude is not logged in with a subscription; run `ai-council login claude`".to_string(),
        ));
    }
    Ok(())
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => compat::repr_str(text),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(python_repr).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::Object(entries) => {
            let rendered: Vec<String> = entries
                .iter()
                .map(|(key, item)| format!("{}: {}", compat::repr_str(key), python_repr(item)))
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
    }
}

/// Python's `str(value)`: strings without quotes, everything else as its repr.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

async fn tell(stdin: &mut ChildStdin, message: &Value) -> Result<(), String> {
    let mut line = compat::json_dumps(message).into_bytes();
    line.push(b'\n');
    stdin
        .write_all(&line)
        .await
        .map_err(|error| error.to_string())?;
    stdin.flush().await.map_err(|error| error.to_string())?;
    Ok(())
}

async fn request(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    id: i64,
    method: &str,
    params: Value,
) -> Result<Map<String, Value>, String> {
    let message = serde_json::json!({"id": id, "method": method, "params": params});
    tell(stdin, &message).await?;
    let mut line = String::new();
    loop {
        line.clear();
        let read = stdout
            .read_line(&mut line)
            .await
            .map_err(|error| error.to_string())?;
        if read == 0 {
            return Err("it ended early".to_string());
        }
        let Ok(Value::Object(message)) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let matches_id = matches!(
            message.get("id"),
            Some(Value::Number(number)) if number.as_f64() == Some(id as f64)
        );
        if matches_id && !message.contains_key("method") {
            if let Some(result) = message.get("result").and_then(Value::as_object) {
                return Ok(result.clone());
            }
            let error = match message.get("error") {
                Some(value) => python_str(value),
                None => "None".to_string(),
            };
            return Err(error.chars().take(300).collect());
        }
    }
}

pub async fn ask_codex(settings: &Settings) -> Result<(Vec<Allowance>, bool), Unreadable> {
    ask_codex_with_timeout(settings, TIMEOUT).await
}

pub async fn ask_codex_with_timeout(
    settings: &Settings,
    timeout: f64,
) -> Result<(Vec<Allowance>, bool), Unreadable> {
    let boxed = boxed_with_timeout(settings, &CODEX, &["app-server"], timeout)?;
    let mut process = match tokio::process::Command::new(&boxed.command[0])
        .args(&boxed.command[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(process) => process,
        Err(error) => {
            return Err(Unreadable(format!(
                "codex could not be started: {error}"
            )));
        }
    };
    let result = codex_dialogue(&mut process, timeout).await;
    let stopped = sandbox::stop(&boxed.unit, &mut process).await;
    if let Err(error) = stopped {
        return Err(Unreadable(format!(
            "codex did not say how much is left: {error}"
        )));
    }
    let said = match result {
        Ok(said) => said,
        Err(DialogueError::TimedOut) => {
            return Err(Unreadable(
                "codex did not say how much is left".to_string(),
            ));
        }
        Err(DialogueError::Other(error)) => {
            return Err(Unreadable(format!(
                "codex did not say how much is left: {error}"
            )));
        }
    };
    let result = complete_codex_allowances(&Value::Object(said))
        .map_err(|_| Unreadable("codex did not say clearly how much is left".to_string()))?;
    Ok(result)
}

enum DialogueError {
    TimedOut,
    Other(String),
}

async fn codex_dialogue(
    process: &mut Child,
    timeout: f64,
) -> Result<Map<String, Value>, DialogueError> {
    let Some(mut stdin) = process.stdin.take() else {
        return Err(DialogueError::Other("stdin is not piped".to_string()));
    };
    let Some(stdout) = process.stdout.take() else {
        return Err(DialogueError::Other("stdout is not piped".to_string()));
    };
    let mut stdout = BufReader::new(stdout);
    let work = async {
        let client = serde_json::json!({"name": "ai-council", "version": "1"});
        request(
            &mut stdin,
            &mut stdout,
            1,
            "initialize",
            serde_json::json!({"clientInfo": client}),
        )
        .await?;
        tell(&mut stdin, &serde_json::json!({"method": "initialized"})).await?;
        request(
            &mut stdin,
            &mut stdout,
            2,
            "account/rateLimits/read",
            Value::Null,
        )
        .await
    };
    match tokio::time::timeout(Duration::from_secs_f64(timeout), work).await {
        Err(_) => Err(DialogueError::TimedOut),
        Ok(Err(error)) => Err(DialogueError::Other(error)),
        Ok(Ok(said)) => Ok(said),
    }
}

/// What `cli.main._refresh` does: ask every enabled provider what is left and keep it.
pub async fn refresh(settings: &Settings, db: &Rc<Database>) -> Result<(), DbError> {
    for (name, provider) in settings.providers.iter() {
        if !provider.enabled {
            continue;
        }
        match provider.kind.as_str() {
            "claude" => {
                // how much is left it says only in answers
                if let Err(error) = check_claude(settings).await {
                    println!("{name}: {error}");
                }
            }
            "codex" => match ask_codex(settings).await {
                Ok((found, _)) => {
                    Allowances::new(Rc::clone(db)).save(name, &found, true)?;
                }
                Err(error) => println!("{name}: {error}"),
            },
            "antigravity" => match ask_antigravity(settings).await {
                Ok(found) => {
                    Allowances::new(Rc::clone(db)).save(name, &found, true)?;
                }
                Err(error) => println!("{name}: {error}"),
            },
            _ => {}
        }
    }
    Ok(())
}

pub async fn ask_antigravity(settings: &Settings) -> Result<Vec<Allowance>, Unreadable> {
    ask_antigravity_with_timeout(settings, TIMEOUT).await
}

pub async fn ask_antigravity_with_timeout(
    settings: &Settings,
    timeout: f64,
) -> Result<Vec<Allowance>, Unreadable> {
    let boxed = boxed_with_timeout(settings, &ANTIGRAVITY, &["usage", "--json"], timeout)?;
    let done = match sandbox::supervise(
        &boxed.command,
        &boxed.unit,
        timeout,
        1 << 20,
        &[],
        None,
        CancellationToken::new(),
    )
    .await
    {
        Ok(done) => done,
        Err(error) => {
            return Err(Unreadable(format!(
                "agy did not say clearly how much is left: {error}"
            )));
        }
    };
    if done.exit_code != 0 || done.truncated {
        return Err(Unreadable(format!(
            "agy did not say clearly how much is left: exit code {}",
            done.exit_code
        )));
    }
    let report = match raw_decode(&done.output) {
        Ok(report) => report,
        Err(error) => {
            return Err(Unreadable(format!(
                "agy did not say clearly how much is left: {error}"
            )));
        }
    };
    complete_antigravity_allowances(&report).map_err(|error| {
        Unreadable(format!(
            "agy did not say clearly how much is left: {error}"
        ))
    })
}
