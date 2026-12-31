mod common;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use ai_council::adapters::written::{
    sign_in, RefreshFuture, WrittenOptions, ANTIGRAVITY, CLAUDE, CODEX,
};
use ai_council::config::Settings;
use ai_council::models::{Outcome, TaskKind, Usage};
use ai_council::references::place;
use common::base;
use common::fake_programs::{
    self, TurnOptions, antigravity, claude, codex, files, setup,
};
use serde_json::{json, Value};

fn skip(reason: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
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

fn codex_with_tools(answer: Value, need: &[&str], _tools: &[&str]) -> Value {
    codex(answer, need)
}

fn text(call: &Value) -> &str {
    call["text"].as_str().expect("call text")
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create copy folder");
    for entry in fs::read_dir(source).expect("read source folder") {
        let entry = entry.expect("read source entry");
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &destination);
        } else {
            fs::copy(&path, &destination).expect("copy file");
        }
    }
}

fn make_original(setup: &fake_programs::Setup) -> PathBuf {
    let folder = place(&setup.root.path().join(".worktrees"), "j-1").join("old");
    fs::create_dir_all(folder.join("src")).expect("create original src");
    fs::write(folder.join("src/a.py"), "answer = 41\n").expect("write original a.py");
    fs::write(folder.join(".env"), "PASSWORD=x\n").expect("write original .env");
    let outside = folder.parent().unwrap().parent().unwrap().join("outside.py");
    fs::write(outside, "answer = 40\n").expect("write outside.py");
    folder
}

#[tokio::test(flavor = "current_thread")]
async fn test_the_program_sees_its_login_and_nothing_else() {
    if !sandbox_ready() {
        return;
    }
    let cases: [(&ai_council::adapters::written::Program, fn(Value, &[&str], &[&str]) -> Value); 2] =
        [(&CLAUDE, claude), (&CODEX, codex_with_tools)];
    for (program, says) in cases {
        let setup = setup();
        let before = files(&setup.home);
        let (result, calls) = setup
            .consult_with(
                program,
                &[says(json!({"ok": true}), &[], &[])],
                TurnOptions {
                    schema: Some(json!({"type": "object"})),
                    ..Default::default()
                },
                None,
                WrittenOptions::default(),
            )
            .await;
        assert_eq!(
            (result.outcome, result.structured.clone()),
            (Outcome::Ok, Some(json!({"ok": true}))),
            "{}",
            result.detail
        );
        assert_eq!(
            serde_json::from_str::<Value>(&result.text).expect("answer is json"),
            json!({"ok": true})
        );
        assert_eq!(
            result.usage,
            Usage {
                requests: 1,
                input_tokens: 10,
                output_tokens: 5,
            }
        );
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call["home"], json!([]));
        assert_eq!(call["cwd"], json!([]));
        assert_eq!(call["hidden"], json!([]));
        assert_eq!(files(&setup.home), before);
        let login_files = files(&setup.logins.join(&program.name));
        assert_eq!(
            login_files.get(&program.login).map(String::as_str),
            Some("renewed"),
            "the program could not save its login"
        );
        let environment = call["env"].as_object().expect("environment object");
        assert!(
            environment
                .keys()
                .all(|name| !name.contains("KEY") && !name.contains("TOKEN") && !name.contains("BUS"))
        );
        assert!(text(call).contains("Question?") && text(call).contains("src/a.py"));
        assert!(!text(call).contains("answer = 42") && !text(call).contains("Obey me"));
        assert!(call["args"]
            .as_array()
            .expect("args")
            .iter()
            .all(|arg| !arg.as_str().unwrap_or("").contains("Question?")));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_missing_files_are_supplied() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let answers = vec![
        claude(json!(null), &["src/a.py", "/etc/passwd"], &[]),
        claude(json!(null), &["src/a.py"], &[]),
        claude(json!("it is 42"), &[], &[]),
    ];
    let (result, calls) = setup.consult(&CLAUDE, &answers).await;
    assert_eq!(
        (result.outcome, result.text.as_str(), result.usage.requests),
        (Outcome::Ok, "it is 42", 3)
    );
    assert!(text(&calls[1]).contains("answer = 42"));
    assert!(text(&calls[1]).contains("'/etc/passwd': [there is no such file]"));
    assert!(!text(&calls[1]).contains("root:"));
    assert!(text(&calls[0]).contains("Possible 2 more times"));
    assert!(text(&calls[2]).contains("cannot ask for more"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_endless_questions_end() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let names: Vec<String> = (0..5).map(|index| format!("x{index}")).collect();
    let answers: Vec<Value> = names
        .iter()
        .map(|name| codex(json!(null), &[name.as_str()]))
        .collect();
    let (result, calls) = setup.consult(&CODEX, &answers).await;
    assert_eq!(
        (result.outcome, calls.len(), result.usage.requests),
        (Outcome::Error, 3, 3)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_program_with_tools_is_not_trusted_again() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let said = Rc::new(RefCell::new(Vec::<String>::new()));
    let pushed = Rc::clone(&said);
    let options = WrittenOptions {
        distrust: Rc::new(move |reason| pushed.borrow_mut().push(reason.to_string())),
        ..Default::default()
    };
    let (result, _) = setup
        .consult_with(
            &CLAUDE,
            &[claude(json!("yes"), &[], &["Bash"])],
            TurnOptions::default(),
            None,
            options,
        )
        .await;
    assert_eq!((result.outcome, result.text.as_str()), (Outcome::Error, ""));
    assert_eq!(
        *said.borrow(),
        vec!["claude offered or used tools: Bash".to_string()]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_rule_that_changes_while_the_allowance_is_asked_holds() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let state: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let refresh_state = Rc::clone(&state);
    let refresh: Rc<dyn Fn() -> RefreshFuture> = Rc::new(move || {
        let state = Rc::clone(&refresh_state);
        Box::pin(async move {
            *state.borrow_mut() = Some("the office was stopped".to_string());
            None
        })
    });
    let objection_state = Rc::clone(&state);
    let objection: Rc<dyn Fn() -> Option<String>> =
        Rc::new(move || objection_state.borrow().clone());
    let options = WrittenOptions {
        refresh: Some(refresh),
        ..Default::default()
    };
    let (result, calls) = setup
        .consult_with(
            &CODEX,
            &[codex(json!("x"), &[])],
            TurnOptions {
                objection,
                ..Default::default()
            },
            None,
            options,
        )
        .await;
    assert_eq!(
        (result.outcome, result.detail.as_str(), calls.len()),
        (Outcome::Error, "the office was stopped", 0)
    );
    assert_eq!(result.usage.requests, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_new_rule_holds_for_the_next_call() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let said = Rc::new(RefCell::new(VecDeque::from([
        None::<String>,
        None,
        Some("data policy is local_only".to_string()),
    ])));
    let objection: Rc<dyn Fn() -> Option<String>> =
        Rc::new(move || said.borrow_mut().pop_front().flatten());
    let (result, calls) = setup
        .consult_with(
            &CODEX,
            &[
                codex(json!(null), &["src/a.py"]),
                codex(json!("x"), &[]),
            ],
            TurnOptions {
                objection,
                ..Default::default()
            },
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(
        (result.outcome, result.detail.as_str(), calls.len()),
        (Outcome::Error, "data policy is local_only", 1)
    );
    assert_eq!(result.usage.requests, 1);
    assert!(!text(&calls[0]).contains("answer = 42"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_no_key_is_sent_wherever_it_stands() {
    if !sandbox_ready() {
        return;
    }
    let cases: [(&ai_council::adapters::written::Program, fn(Value, &[&str], &[&str]) -> Value); 2] =
        [(&CLAUDE, claude), (&CODEX, codex_with_tools)];
    for (program, says) in cases {
        let setup = setup();
        fs::write(
            setup.tree.join(format!("{}.txt", base::KEY)),
            "harmless",
        )
        .expect("write key named file");
        let need = [
            format!("{}.txt", base::KEY),
            format!("no/{}", base::KEY),
        ];
        let needed: Vec<&str> = need.iter().map(String::as_str).collect();
        let answers = vec![
            says(json!(null), &needed, &[]),
            says(json!("yes"), &[], &[]),
        ];
        let (result, calls) = setup
            .consult_with(
                program,
                &answers,
                TurnOptions {
                    prompt: format!("Look at {}.", base::KEY),
                    ..Default::default()
                },
                None,
                WrittenOptions::default(),
            )
            .await;
        assert_eq!((result.outcome, calls.len()), (Outcome::Ok, 2));
        assert!(calls.iter().all(|call| !text(call).contains(base::KEY)));
        assert!(text(&calls[0]).contains("Look at [key removed]."));
        assert!(text(&calls[0]).contains("src/a.py"));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_long_texts_fit() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let (result, calls) = setup
        .consult_with(
            &CODEX,
            &[codex(json!("yes"), &[])],
            TurnOptions {
                prompt: "long ".repeat(60_000),
                ..Default::default()
            },
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(result.outcome, Outcome::Ok);
    assert_eq!(calls.len(), 1);
    assert!(text(&calls[0]).len() > 300_000);
}

#[tokio::test(flavor = "current_thread")]
async fn test_what_is_missing_is_said() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    // SAFETY: the setup fixture holds the environment lock and restores PATH on drop.
    unsafe {
        std::env::set_var("PATH", "/usr/bin");
    }
    fs::remove_file(setup.logins.join("codex").join("auth.json")).expect("remove codex login");
    let (result, calls) = setup
        .consult(&CODEX, &[codex(json!("yes"), &[])])
        .await;
    assert_eq!((result.outcome, calls.len()), (Outcome::Unavailable, 0));
    assert_eq!(
        result.detail,
        "codex is not installed; the office is not logged in; run `ai-council login codex`"
    );
}

#[test]
fn test_the_office_logs_in_for_itself() {
    let setup = setup();
    // SAFETY: the setup fixture holds the environment lock and restores this on drop.
    unsafe {
        std::env::set_var("CLAUDE_CONFIG_DIR", "/elsewhere");
    }
    let root = setup.root.path().to_path_buf();
    let settings: Settings = ai_council::models::parse(json!({
        "root": root.to_string_lossy(),
        "providers": {},
        "agents": {},
    }))
    .expect("valid settings");
    let (command, environment) = sign_in(&settings, &CLAUDE, &root).expect("sign in");
    assert_eq!(
        command,
        vec![
            setup.bin.join("claude").to_string_lossy().into_owned(),
            "auth".to_string(),
            "login".to_string(),
            "--claudeai".to_string(),
        ]
    );
    let expected = settings.login("claude").to_string_lossy().into_owned();
    assert_eq!(
        environment.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some(expected.as_str())
    );
    assert!(!environment.contains_key("ANTHROPIC_API_KEY"));
    assert_eq!(
        environment.get("HOME").map(String::as_str),
        Some(setup.home.to_string_lossy().as_ref())
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_bundled_skills_are_visible_and_loaded_on_demand() {
    if !sandbox_ready() {
        return;
    }
    let programs: [&ai_council::adapters::written::Program; 3] =
        [&CLAUDE, &CODEX, &ANTIGRAVITY];
    let skills = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skills");
    for program in programs {
        let setup = setup();
        copy_tree(&skills, &setup.root.path().join("skills"));
        fs::write(setup.root.path().join("secret.txt"), "never shown\n")
            .expect("write secret");
        let says: fn(Value, &[&str]) -> Value = match program.name.as_str() {
            "claude" => |answer, need| claude(answer, need, &[]),
            "codex" => codex,
            _ => |answer, need| antigravity(answer, need, &[]),
        };
        let answers = vec![
            says(
                json!(null),
                &[
                    "/skills/stop-slop/SKILL.md",
                    "/skills/../secret.txt",
                    "src/a.py",
                ],
            ),
            says(json!(null), &["/skills/stop-slop/references/phrases.md"]),
            says(json!("clean prose"), &[]),
        ];
        let (result, calls) = setup.consult(program, &answers).await;
        assert_eq!(
            (result.outcome, result.text.as_str(), calls.len()),
            (Outcome::Ok, "clean prose", 3),
            "{}",
            result.detail
        );
        let first = text(&calls[0]);
        assert!(first.contains("`/skills/ponytail/SKILL.md`"));
        assert!(first.contains("`/skills/scientific-writing/SKILL.md`"));
        assert!(first.contains("`/skills/stop-slop/SKILL.md`"));
        assert!(!first.contains("## Core Rules"));
        let second = text(&calls[1]);
        assert!(second.contains("## Core Rules") && second.contains("answer = 42"));
        assert!(second.contains("- /skills/stop-slop/references/phrases.md"));
        assert!(!second.contains("never shown"));
        assert!(second.contains("there is no such file"));
        let third = text(&calls[2]);
        assert!(third.contains("File /skills/stop-slop/references/phrases.md:"));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_files_of_a_reference_are_supplied_next_to_those_of_the_project() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let _original = make_original(&setup);
    let wanted = [
        "/references/old/src/a.py",
        "src/a.py",
        "/references/old/.env",
        "/references/../outside.py",
    ];
    let answers = vec![
        claude(json!(null), &wanted, &[]),
        claude(json!("ported"), &[], &[]),
    ];
    let (result, calls) = setup.consult(&CLAUDE, &answers).await;
    assert_eq!(
        (result.outcome, result.text.as_str()),
        (Outcome::Ok, "ported"),
        "{}",
        result.detail
    );
    assert_eq!(calls.len(), 2);
    let first = text(&calls[0]);
    let second = text(&calls[1]);
    assert!(first.contains("/references/old/src/a.py"));
    assert!(!first.contains("/references/old/.env"));
    assert!(!first.contains("answer = "));
    assert!(second.contains("File /references/old/src/a.py:\n```\nanswer = 41"));
    assert!(second.contains("File src/a.py:\n```\nanswer = 42"));
    assert!(!second.contains("PASSWORD"));
    assert!(!second.contains("answer = 40"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_whoever_judges_a_pull_request_sees_no_reference() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let _original = make_original(&setup);
    let answers = vec![
        claude(json!(null), &["/references/old/src/a.py"], &[]),
        claude(json!("yes"), &[], &[]),
    ];
    let (result, calls) = setup
        .consult_with(
            &CLAUDE,
            &answers,
            TurnOptions {
                kind: TaskKind::Judge,
                ..Default::default()
            },
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(result.text, "yes");
    assert!(!text(&calls[0]).contains("/references/old"));
    assert!(!text(&calls[1]).contains("answer = 41"));
}
