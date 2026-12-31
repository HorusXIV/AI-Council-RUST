mod common;

use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;

use ai_council::adapters::allowances::{self, Allowances, Unreadable};
use ai_council::adapters::formats::Allowance;
use ai_council::adapters::registry::default_adapters;
use ai_council::adapters::written::{sign_in, with_files, ANTIGRAVITY};
use ai_council::config::{ProviderConfig, Settings};
use ai_council::db::Database;
use ai_council::models::{parse, Outcome, Role};
use ai_council::orchestrator::office::Orchestrator;
use common::base;
use common::fake_programs::{antigravity, setup, TurnOptions};
use serde_json::{json, Value};

fn skip(reason: &str) {
    let _ = writeln!(std::io::stderr(), "skipped: {reason}");
}

fn sandbox_ready() -> bool {
    let missing = base::missing_tools();
    if !missing.is_empty() {
        skip(&format!("not installed: {}", missing.join(", ")));
        return false;
    }
    if !base::user_session_available() {
        skip("a user session (XDG_RUNTIME_DIR)");
        return false;
    }
    let healthy = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !healthy {
        skip("a systemd user session");
        return false;
    }
    true
}

fn usage(buckets: &[Value]) -> String {
    serde_json::to_string(&json!({
        "command": {"data": {"groups": [{"buckets": buckets}]}}
    }))
    .expect("encode usage")
}

fn bucket(id: &str, left: f64) -> Value {
    json!({
        "id": id,
        "window": "5h",
        "remaining_fraction": left,
        "reset_time": "2099-01-01T00:00:00Z",
    })
}

fn bucket_with(id: &str, left: f64, fields: Value) -> Value {
    let mut base = bucket(id, left);
    if let Value::Object(extra) = fields {
        if let Value::Object(target) = &mut base {
            for (key, value) in extra {
                target.insert(key, value);
            }
        }
    }
    base
}

fn settings(root: &Path, providers: Value, agents: Value) -> Settings {
    parse(json!({
        "root": root.to_string_lossy(),
        "providers": providers,
        "agents": agents,
        "slice": base::slice(),
    }))
    .expect("valid test settings")
}

fn names_but_test_files(folder: &Path) -> HashSet<String> {
    fs::read_dir(folder)
        .expect("read folder")
        .map(|entry| entry.expect("folder entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name != "answers.json" && name != "calls.jsonl")
        .collect()
}

struct EnvVar {
    key: &'static str,
    old: Option<OsString>,
}

impl EnvVar {
    fn set(key: &'static str, value: &str) -> Self {
        let old = env::var_os(key);
        // SAFETY: the setup fixture holds the environment lock, and Drop restores the previous value.
        unsafe {
            env::set_var(key, value);
        }
        Self { key, old }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        // SAFETY: the setup fixture still holds the environment lock, and this restores the previous value.
        unsafe {
            match &self.old {
                Some(value) => env::set_var(self.key, value),
                None => env::remove_var(self.key),
            }
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_what_the_program_gets_and_sees() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let _dbus = EnvVar::set("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus");
    let _key = EnvVar::set("GEMINI_API_KEY", "paid");
    let (result, calls) = setup
        .consult_with(
            &ANTIGRAVITY,
            &[antigravity(json!("yes"), &[], &[])],
            TurnOptions {
                prompt: "Is it\n/right?".to_string(),
                ..Default::default()
            },
            None,
            Default::default(),
        )
        .await;
    assert_eq!(
        (
            result.outcome,
            result.text.as_str(),
            result.usage.total()
        ),
        (Outcome::Ok, "yes", 120),
        "{}",
        result.detail
    );
    assert_eq!(calls.len(), 1, "one call expected");
    let call = &calls[0];
    let text = call["text"].as_str().expect("call text");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1);
    let said: Value = serde_json::from_str(lines[0]).expect("user event");
    assert_eq!(said["event"], "user");
    let content = said["message"]["content"].as_str().expect("content");
    assert!(content.starts_with("Is it\n/right?"));
    let form: Value = serde_json::from_str(content.split('\n').last().unwrap())
        .expect("form in content");
    assert_eq!(
        form,
        with_files(json!({"type": "string"})),
        "the program itself does not tell the model"
    );
    assert_eq!(call["hidden"], json!([]));
    assert_eq!(call["cwd"], json!([]));
    assert_eq!(call["home"], json!([".gemini"]));
    let environment = call["env"].as_object().expect("environment");
    for name in [
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "GEMINI_API_KEY",
    ] {
        assert!(!environment.contains_key(name), "{name} reached the program");
    }
    let run = call["run"].as_array().expect("/run entries");
    assert!(
        !run.iter().any(|entry| entry == "user"),
        "the keyring can be reached"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_there_are_no_tools_and_no_credits() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let (_, calls) = setup
        .consult_with(
            &ANTIGRAVITY,
            &[antigravity(json!("yes"), &[], &[])],
            TurnOptions::default(),
            None,
            Default::default(),
        )
        .await;
    assert_eq!(calls.len(), 1, "one call expected");
    let call = &calls[0];
    let args: Vec<&str> = call["args"]
        .as_array()
        .expect("args")
        .iter()
        .map(|arg| arg.as_str().expect("argument"))
        .collect();
    let settings_at = args
        .iter()
        .position(|arg| *arg == "--settings")
        .expect("--settings");
    let settings: Value =
        serde_json::from_str(args[settings_at + 1]).expect("settings JSON");
    assert_eq!(settings["useG1Credits"], json!(false));
    assert_eq!(settings["toolPermission"], json!("strict"));
    let agent_at = args
        .iter()
        .position(|arg| *arg == "--agent")
        .expect("--agent");
    assert_eq!(args[agent_at + 1], "office");
    assert!(!args.contains(&"-p") && !args.contains(&"--json-schema"));
    let agents = call["agents"].as_object().expect("agents");
    assert_eq!(agents.len(), 1);
    let (_, text) = agents.iter().next().unwrap();
    let text = text.as_str().expect("agent text");
    assert!(text.contains("tools: []"));
    assert!(text.contains("excludeDefaultComponents: true"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_tool_stops_the_provider() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let said: Rc<std::cell::RefCell<Vec<String>>> = Rc::new(std::cell::RefCell::new(Vec::new()));
    let pushed = Rc::clone(&said);
    let options = ai_council::adapters::written::WrittenOptions {
        distrust: Rc::new(move |reason| pushed.borrow_mut().push(reason.to_string())),
        ..Default::default()
    };
    let (result, _) = setup
        .consult_with(
            &ANTIGRAVITY,
            &[antigravity(json!("yes"), &[], &["run_command"])],
            TurnOptions::default(),
            None,
            options,
        )
        .await;
    assert_eq!(result.outcome, Outcome::Error);
    assert!(result.text.is_empty());
    assert_eq!(
        *said.borrow(),
        vec!["antigravity offered or used tools: run_command".to_string()]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_only_the_login_stays() {
    if !sandbox_ready() {
        return;
    }
    for answer in [
        antigravity(json!("yes"), &[], &[]),
        json!({"events": [], "exit": 1}),
    ] {
        let setup = setup();
        let folder = setup.logins.join("antigravity");
        fs::write(folder.join("installation_id"), "i").unwrap();
        symlink(&setup.home, folder.join("link")).unwrap();
        setup
            .consult_with(
                &ANTIGRAVITY,
                &[answer],
                TurnOptions::default(),
                None,
                Default::default(),
            )
            .await;
        let left = names_but_test_files(&folder);
        let expected: HashSet<String> = ["antigravity-oauth-token", "installation_id"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(left, expected);
        assert_eq!(
            fs::read_to_string(folder.join("antigravity-oauth-token")).unwrap(),
            "renewed"
        );
        assert!(
            setup.home.join(".ssh").join("auth.json").exists(),
            "a link was followed"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_newer_versions_name_the_login_differently() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let folder = setup.logins.join("antigravity");
    fs::rename(
        folder.join("antigravity-oauth-token"),
        folder.join("antigravity-oauth-token-unified"),
    )
    .unwrap();
    fs::write(
        folder.join("antigravity-oauth-token-unified-session"),
        "",
    )
    .unwrap();
    let no_reset = bucket_with("gemini-5h", 0.5, json!({"reset_time": null}));
    fs::write(folder.join("usage.json"), usage(&[no_reset])).unwrap();
    let settings = settings(setup.root.path(), json!({}), json!({}));
    assert_eq!(allowances::ask_antigravity(&settings).await.unwrap().len(), 1);
    let (result, _) = setup
        .consult_with(
            &ANTIGRAVITY,
            &[antigravity(json!("yes"), &[], &[])],
            TurnOptions::default(),
            None,
            Default::default(),
        )
        .await;
    assert_eq!(result.outcome, Outcome::Ok, "{}", result.detail);
    let left = names_but_test_files(&folder);
    let expected: HashSet<String> = [
        "antigravity-oauth-token-unified",
        "antigravity-oauth-token-unified-session",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(left, expected);
    assert_eq!(
        fs::read_to_string(folder.join("antigravity-oauth-token-unified")).unwrap(),
        "renewed"
    );
    fs::remove_file(folder.join("antigravity-oauth-token-unified")).unwrap();
    let (result, _) = setup
        .consult_with(
            &ANTIGRAVITY,
            &[antigravity(json!("yes"), &[], &[])],
            TurnOptions::default(),
            None,
            Default::default(),
        )
        .await;
    assert_eq!(result.outcome, Outcome::Unavailable);
    assert!(
        result.detail.contains("ai-council login antigravity"),
        "{}",
        result.detail
    );
}

fn bubblewrap_ready() -> bool {
    if base::which("bwrap").is_none() {
        skip("not installed: bwrap");
        return false;
    }
    let works = Command::new("bwrap")
        .args(["--unshare-user", "--ro-bind", "/", "/", "--", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !works {
        skip("a working bubblewrap");
        return false;
    }
    true
}

#[test]
fn test_the_login_never_reaches_the_keyring() {
    if !bubblewrap_ready() {
        return;
    }
    let setup = setup();
    let _dbus = EnvVar::set("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus");
    let settings = settings(setup.root.path(), json!({}), json!({}));
    let folder = setup.root.path().join("empty");
    fs::create_dir(&folder).unwrap();
    let login = settings.login("antigravity");
    let (command, environment) = sign_in(&settings, &ANTIGRAVITY, &folder).expect("sign in");
    let executable = if command[0].contains('/') {
        command[0].clone()
    } else {
        base::which(&command[0])
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| command[0].clone())
    };
    let mut run = Command::new(executable);
    run.args(&command[1..])
        .env_clear()
        .current_dir(&folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (key, value) in environment.iter() {
        run.env(key, value);
    }
    let mut child = run.spawn().expect("start login");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"a code\n")
        .expect("write code");
    let output = child.wait_with_output().expect("wait for login");
    assert!(
        output.status.success(),
        "login failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(login.join("antigravity-oauth-token")).unwrap(),
        "a code\n"
    );
    let seen: Value =
        serde_json::from_str(&fs::read_to_string(login.join("seen.json")).unwrap()).unwrap();
    let environment = seen["env"].as_object().expect("seen env");
    assert!(!environment.contains_key("DBUS_SESSION_BUS_ADDRESS"));
    let run_entries = seen["run"].as_array().expect("seen run");
    assert!(!run_entries.iter().any(|entry| entry == "user"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_only_the_allowance_of_gemini_counts() {
    if !sandbox_ready() {
        return;
    }
    let cases = vec![
        (
            vec![bucket("gemini-5h", 0.5), bucket("3p-5h", 0.0)],
            Outcome::Ok,
            true,
        ),
        (
            vec![bucket("gemini-5h", 0.04), bucket("3p-5h", 1.0)],
            Outcome::Quota,
            false,
        ),
        (
            vec![bucket("gemini-5h", 0.5), bucket("gemini-weekly", 0.01)],
            Outcome::Quota,
            false,
        ),
        (vec![bucket("3p-5h", 1.0)], Outcome::Unavailable, false),
        (vec![], Outcome::Unavailable, false),
    ];
    for (buckets, outcome, calls) in cases {
        let setup = setup();
        let folder = setup.logins.join("antigravity");
        fs::write(folder.join("usage.json"), usage(&buckets)).unwrap();
        fs::write(
            folder.join("answers.json"),
            serde_json::to_string(&json!([antigravity(json!("yes"), &[], &[])])).unwrap(),
        )
        .unwrap();
        let provider: ProviderConfig =
            parse(json!({"kind": "antigravity", "reach": "external"})).unwrap();
        assert_eq!(provider.kind, "antigravity");
        let staff = json!({
            "rosa": base::agent_for("rosa", Role::SeniorReviewer, "gemini"),
        });
        let settings = Rc::new(settings(
            setup.root.path(),
            json!({"gemini": provider}),
            staff,
        ));
        fs::create_dir_all(settings.state()).unwrap();
        let db = Rc::new(Database::open(&settings.database()).expect("open database"));
        let office = Orchestrator::new(Rc::clone(&settings), Rc::clone(&db), |office| {
            default_adapters(office)
        });
        let log = setup.root.path().join("logs").join("turn.1.log");
        let adapter = office
            .adapters
            .borrow()
            .get("gemini")
            .expect("gemini adapter")
            .clone();
        let turn = setup.turn_for(&ANTIGRAVITY, TurnOptions::default());
        let result = adapter.run(turn).await;
        assert_eq!(
            (result.outcome, log.exists()),
            (outcome, calls),
            "{}",
            result.detail
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_what_is_left_is_asked_inside_the_box() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let folder = setup.logins.join("antigravity");
    let settings = settings(setup.root.path(), json!({}), json!({}));
    let no_reset = bucket_with("gemini-5h", 0.5, json!({"reset_time": null}));
    fs::write(folder.join("usage.json"), usage(&[no_reset])).unwrap();
    assert_eq!(
        allowances::ask_antigravity(&settings).await.unwrap(),
        vec![Allowance {
            name: "gemini-5h (5h)".to_string(),
            used: 0.5,
            resets_at: None,
        }]
    );
    fs::write(folder.join("code"), "1").unwrap();
    let error: Unreadable = allowances::ask_antigravity(&settings).await.unwrap_err();
    assert!(error.to_string().contains("exit code 1"), "{error}");
    fs::write(folder.join("code"), "0").unwrap();
    let good = bucket("gemini", 0.5);
    let wrong = vec![
        json!({"id": ""}),
        json!({"remaining_fraction": null}),
        json!({"remaining_fraction": 1.5}),
        json!({"reset_time": "soon"}),
    ];
    let mut cases: Vec<Vec<Value>> = vec![vec![], vec![good.clone(), good.clone()]];
    for w in wrong {
        let mut other = good.clone();
        other["id"] = json!("other");
        if let Value::Object(extra) = w {
            if let Value::Object(target) = &mut other {
                for (key, value) in extra {
                    target.insert(key, value);
                }
            }
        }
        cases.push(vec![good.clone(), other]);
    }
    for buckets in cases {
        fs::write(folder.join("usage.json"), usage(&buckets)).unwrap();
        let error = allowances::ask_antigravity(&settings).await.unwrap_err();
        assert!(
            error.to_string().contains("clearly"),
            "buckets={buckets:?}: {error}"
        );
    }
    fs::remove_file(folder.join("antigravity-oauth-token")).unwrap();
    let error = allowances::ask_antigravity(&settings).await.unwrap_err();
    assert!(
        error.to_string().contains("ai-council login antigravity"),
        "{error}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_only_what_is_switched_on_is_asked_what_is_left() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    fs::write(
        setup.logins.join("antigravity").join("usage.json"),
        usage(&[bucket("gemini-5h", 0.5)]),
    )
    .unwrap();
    let (_folder, db) = base::db();
    for enabled in [false, true] {
        let provider: ProviderConfig = parse(json!({
            "kind": "antigravity",
            "reach": "external",
            "enabled": enabled,
        }))
        .unwrap();
        let settings = settings(
            setup.root.path(),
            json!({"gemini": provider}),
            json!({}),
        );
        allowances::refresh(&settings, &db).await.unwrap();
        let known = Allowances::new(Rc::clone(&db))
            .known("gemini")
            .unwrap();
        assert_eq!(!known.is_empty(), enabled, "enabled={enabled}");
    }
}
