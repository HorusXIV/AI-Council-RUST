mod common;

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use ai_council::compat;
use ai_council::config::load;
use ai_council::conventions as c;
use ai_council::models::{
    ChangeType, Decision, Role, TaskContract, TaskState as S, ValidationReport, now, parse,
};
use ai_council::orchestrator::store::TaskFields;
use common::base;
use serde_json::{Value, json};

const NO_PATHS: &[&str] = &[];

fn merge(base: &mut Value, extra: Value) {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, item) in extra {
            base.insert(key.clone(), item.clone());
        }
    }
}

fn contract(objective: &str, fields: Value) -> TaskContract {
    let mut value = json!({"objective": objective});
    merge(&mut value, fields);
    parse(value).expect("valid test contract")
}

fn plain(objective: &str) -> TaskContract {
    contract(objective, json!({}))
}

#[test]
fn test_whatever_an_objective_says_git_can_use_the_names() {
    for objective in [
        " ",
        "\n\t",
        "...",
        "fix: .",
        "x\0y",
        "\u{202e}x",
        "🎉",
        "-rf / --force",
    ] {
        let subject = c::subject(&plain(objective), NO_PATHS);
        let branch = c::branch_name(&plain(objective), NO_PATHS);
        assert!(subject.chars().all(compat::is_printable));
        assert!(!subject.split_once(": ").expect("subject type").1.trim().is_empty());
        let status = Command::new("git")
            .args(["check-ref-format", "--branch", &branch])
            .status()
            .expect("run git");
        assert!(status.success(), "git rejected branch {branch:?}");
    }
}

#[test]
fn test_type_of_a_change() {
    let cases: &[(&str, Value, &[&str], &str)] = &[
        (
            "Add discount codes",
            json!({}),
            &["src/a.py", "tests/test_a.py"],
            "feat",
        ),
        ("Fix the crash without a name", json!({}), &["src/a.py"], "fix"),
        ("Fix a typo", json!({}), &["README.md", "docs/a.txt"], "docs"),
        (
            "Cover expired codes",
            json!({}),
            &["tests/unit/test_a.py", "web/a.test.mjs"],
            "test",
        ),
        ("Cover expired codes", json!({"kind": "test"}), &[], "test"),
        ("Rename the parser", json!({}), &["src/a.py"], "refactor"),
        (
            "Rename the parser",
            json!({"change": "chore"}),
            &["src/a.py"],
            "chore",
        ),
        ("docs(api): list all fields", json!({}), &["src/a.py"], "docs"),
        ("Upgrade httpx", json!({}), &["uv.lock"], "chore"),
    ];
    for (objective, fields, paths, expected) in cases {
        assert_eq!(
            c::change_type(&contract(objective, fields.clone()), paths).as_str(),
            *expected,
            "{objective}"
        );
    }
}

#[test]
fn test_subject_of_a_commit() {
    let cases = [
        ("Add discount codes.\n\nMore text", "feat: add discount codes"),
        ("fix(cart): Round prices", "fix(cart): round prices"),
        ("JSON export for orders", "feat: JSON export for orders"),
        ("Fix: the parser", "fix: the parser"),
        (
            &format!("Add {}", "many ".repeat(30)),
            &format!("feat: add{}", " many".repeat(12)),
        ),
        (&format!("{}", "x".repeat(100)), &format!("feat: {}", "x".repeat(66))),
        (
            "Implement parse in durations.py so that the tests in test_durations.py pass. Units are d, h, m and s",
            "feat: implement parse in durations.py",
        ),
        (
            "Add discount codes to the checkout, with limits per customer and an expiry date for each",
            "feat: add discount codes to the checkout",
        ),
        (
            "Add, test and document the export of all orders with their positions in the old format",
            "feat: add, test and document the export of all orders",
        ),
    ];
    for (objective, expected) in cases {
        let found = c::subject(&plain(objective), NO_PATHS);
        assert_eq!(found, expected);
        assert!(found.chars().count() <= c::MAX_SUBJECT);
    }
}

#[test]
fn test_names_are_safe_for_branches() {
    for (text, expected) in [
        ("Übersetze die Größe!", "uebersetze-die-groesse"),
        ("../../etc $(x)", "etc-x"),
        ("???", "change"),
    ] {
        assert_eq!(c::slug(text, None), expected);
    }
}

#[test]
fn test_branches_say_what_they_are_about() {
    assert_eq!(
        c::branch_name(&plain("Fix the JSON parser"), NO_PATHS),
        "fix/fix-the-json-parser"
    );
    assert_eq!(
        c::branch_name(&plain("feat: update council prompt"), NO_PATHS),
        "feat/update-council-prompt"
    );
    assert_eq!(
        c::branch(ChangeType::Fix, "fix(cart): Round prices\n\nMore"),
        "fix/round-prices"
    );
    let task = "Implement parse in durations.py so that the tests in test_durations.py pass";
    assert_eq!(
        c::branch_name(&plain(task), NO_PATHS),
        "feat/implement-parse-in-durations-py"
    );
    let long = c::branch_name(
        &plain(&"Add a very long description ".repeat(5)),
        NO_PATHS,
    );
    assert!(long.chars().count() <= 60 && !long.ends_with('-'));
    assert_eq!(
        c::leading_type([ChangeType::Test, ChangeType::Fix, ChangeType::Docs]),
        ChangeType::Fix
    );
}

#[test]
fn test_text_of_a_pull_request() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = base::job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    for state in [S::Running, S::Validating, S::Completed] {
        store
            .transition(
                &ids["a"],
                state,
                "",
                TaskFields {
                    agent_id: Some(Some("ada".to_string())),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    store
        .transition(&ids["b"], S::Cancelled, "", TaskFields::default())
        .unwrap();
    let report: ValidationReport = parse(json!({
        "passed": true,
        "commands": [
            {"run": "pytest -q", "exit_code": 0, "passed": true, "seconds": 1, "output_tail": ""}
        ]
    }))
    .unwrap();
    let work = vec![
        (
            store.get(&ids["a"]).unwrap(),
            "feat: a".to_string(),
            Some("iris".to_string()),
            Some(report),
        ),
        (
            store.get(&ids["b"]).unwrap(),
            "feat: b".to_string(),
            None,
            None,
        ),
    ];
    let decision = Decision {
        id: "d".to_string(),
        job_id: job.id.clone(),
        task_id: None,
        author: "ada".to_string(),
        title: "T".to_string(),
        body: "B".to_string(),
        data_policy: ai_council::models::DataPolicy::Unset,
        supersedes: None,
        created_at: now(),
    };
    let silent = c::pull_request(&job, &work, std::slice::from_ref(&decision));
    assert!(silent.contains("- feat: a\n") && silent.contains("- **T**: B"));
    for name in ["ada", "iris", "AI-Council"] {
        assert!(!silent.contains(name), "{name} appeared in {silent}");
    }
    let mut named = job.clone();
    named.github = true;
    let text = c::pull_request(&named, &work, &[decision]);
    for expected in [
        "- feat: a (ada, reviewed by iris)",
        "- [x] `pytest -q`",
        "- **T** (ada): B",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in {text}");
    }
    assert!(text.find("## Not included").unwrap() < text.find("- feat: b").unwrap());
}

#[test]
fn test_how_agents_sign() {
    let ben = base::agent("ben", Role::JuniorDeveloper);
    assert_eq!(
        c::author(&ben).to_string(),
        "Ben (m) <ben@ai-council.invalid>"
    );
    let mut kurt = ben.clone();
    kurt.id = "kurt".to_string();
    kurt.provider = "codex".to_string();
    kurt.model = "default".to_string();
    assert_eq!(c::author(&kurt).name, "Kurt (codex)");
    assert_eq!(
        c::merge_message(&plain("Add x"), &["a.md"], None),
        "Merge branch 'docs/add-x'"
    );
}

#[test]
fn test_all_configured_agents_can_sign() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let settings = load(Some(root)).expect("load configuration");
    let names: Vec<String> = settings
        .agents
        .values()
        .map(|agent| c::author(agent).name)
        .collect();
    let unique: HashSet<&String> = names.iter().collect();
    assert_eq!(unique.len(), names.len());
    for name in &names {
        assert!(
            name.chars().next().is_some_and(|first| first.is_alphabetic()),
            "bad name {name:?}"
        );
    }
}

#[test]
fn test_no_name_holds_a_key() {
    let secret = plain(&format!("Use {} for codes", base::KEY));
    let names = [
        c::subject(&secret, NO_PATHS),
        c::branch_name(&secret, NO_PATHS),
        c::merge_message(&secret, NO_PATHS, None),
    ];
    assert_eq!(
        names,
        [
            "feat: use [key removed] for codes",
            "feat/use-key-removed-for-codes",
            "Merge branch 'feat/use-key-removed-for-codes'"
        ]
    );
}
