use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ai_council::orchestrator::office::Orchestrator;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Keep socket paths short enough for sockaddr_un.
pub fn office_root() -> tempfile::TempDir {
    let root = tempfile::Builder::new().prefix("aic-").tempdir_in("/tmp").unwrap();
    fs::create_dir(root.path().join("state")).unwrap();
    root
}

pub fn source(tmp_path: &Path) -> PathBuf {
    let repo = tmp_path.join("source");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("app.py"), "x = 1\n").unwrap();
    fs::write(repo.join("AGENTS.md"), "rules\n").unwrap();
    for args in [
        &["init", "-qb", "main"][..],
        &["add", "-A"][..],
        &["-c", "user.name=u", "-c", "user.email=u@x", "commit", "-qm", "1"][..],
    ] {
        let output = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    repo
}

pub async fn ask(socket: &Path, command: &str, action: Option<&str>, fields: Value) -> Value {
    let mut request = if command == "msg" && action == Some("send") {
        json!({"type": "question", "reply_to": null, "ref": [], "observed": false,
               "urgent": false, "wait": false})
    } else {
        json!({})
    };
    request["command"] = json!(command);
    request["action"] = json!(action);
    request.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let mut bytes = serde_json::to_vec(&request).unwrap();
    bytes.push(b'\n');
    stream.write_all(&bytes).await.unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    serde_json::from_slice(&reply).unwrap()
}

pub fn write(workspace: &Path, name: &str, text: &str) {
    let path = workspace.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub async fn until(mut condition: impl FnMut() -> bool, seconds: f64) {
    tokio::time::timeout(Duration::from_secs_f64(seconds), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("office condition timed out");
}

pub fn integration(office: &Orchestrator, job_id: &str, name: &str) -> Option<String> {
    let path = office.workspaces.tree(job_id, "integration").join(name);
    match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("reading {}: {error}", path.display()),
    }
}
