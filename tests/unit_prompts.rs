mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use ai_council::compat;
use ai_council::github::{Comment, Review};
use ai_council::models::{
    AgentDef, CommandResult, Message, Pull, Task, TaskContract, ValidationReport, parse,
};
use ai_council::orchestrator::prompts::{
    Incomplete, RESCUING, RescueOptions, WorkOptions, advice, change, contract, introduction, judge,
    plan, reply, rescue, review, shorten, work,
};
use ai_council::workspace::Shown;
use common::base;
use serde_json::{Value, json};

fn shown(text: &str) -> Shown {
    Shown {
        text: text.to_string(),
        missing: BTreeMap::new(),
    }
}

fn part_signed(path: &str, lines: usize, sign: &str) -> String {
    format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n")
        + &format!("{sign}{}\n", "x".repeat(99)).repeat(lines)
}

fn part(path: &str, lines: usize) -> String {
    part_signed(path, lines, "+")
}

fn pull() -> Pull {
    parse(json!({
        "job_id": "j",
        "repository": "lea/shop",
        "base": "main",
        "number": 7,
        "title": "feat: codes",
        "since": 0
    }))
    .expect("valid pull")
}

fn in_order(text: &str, parts: &[&str]) {
    let mut at: i64 = -1;
    for part in parts {
        assert_eq!(text.matches(part).count(), 1, "{part}");
        let index = text.find(part).expect("found") as i64;
        assert!(index > at, "{part}");
        at = index;
    }
}

fn fixture(name: &str) -> (Value, String) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("prompts")
        .join(format!("{name}.json"));
    let text = fs::read_to_string(&path).expect("read fixture");
    let value: Value = serde_json::from_str(&text).expect("parse fixture");
    let input = value["input"].clone();
    let output = value["output"]
        .as_str()
        .expect("fixture output is a string")
        .to_string();
    (input, output)
}

fn parse_model<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    parse(value.clone()).expect("valid fixture model")
}

fn parse_list<T: serde::de::DeserializeOwned>(value: &Value) -> Vec<T> {
    value
        .as_array()
        .expect("fixture list")
        .iter()
        .map(parse_model)
        .collect()
}

fn parse_strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("string list")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect()
}

fn parse_report(value: &Value) -> Option<ValidationReport> {
    if value.is_null() {
        None
    } else {
        Some(parse_model(value))
    }
}

#[test]
fn test_a_small_change_is_shown_completely_with_the_code_first() {
    let parts = [
        part("README.md", 1),
        part("tests/test_a.py", 1),
        part("uv.lock", 1),
        part("src/a.py", 1),
    ];
    let text = change(&shown(&parts.concat()), Some(10_000));
    assert_eq!(
        text,
        format!(
            "```diff\n{}{}{}{}```",
            parts[3], parts[1], parts[0], parts[2]
        )
    );
}

#[test]
fn test_what_does_not_fit_is_named() {
    let parts = part("docs/a.md", 5)
        + &part_signed("src/big.py", 90, "-")
        + &part("src/a.py", 3)
        + &part("tests/t.py", 90);
    let text = change(&shown(&parts), Some(2000));
    assert!(text.contains("b/src/a.py") && text.contains("b/docs/a.md") && !text.contains("b/src/big.py"));
    let (shown_part, missing) = text.split_once("NOT SHOWN").expect("missing section");
    assert!(
        missing.contains("- src/big.py, +0 -90 lines\n- tests/t.py, +90 -0 lines")
            && !missing.contains("only the beginning")
    );
    assert!(shown_part.len() < 2100);
}

#[test]
fn test_the_first_file_that_is_too_long_is_shown_in_part() {
    let text = change(
        &shown(&(part("src/big.py", 300) + &part("src/other.py", 300))),
        Some(9000),
    );
    assert!(
        text.contains("+++ b/src/big.py")
            && text.contains("[... shortened ...]")
            && text.len() < 9500
    );
    assert!(text.contains(
        "- src/big.py, +300 -0 lines (only the beginning and the end are shown)\n- src/other.py, +300 -0 lines"
    ));
}

#[test]
fn test_text_that_is_no_diff_does_no_harm() {
    assert_eq!(change(&shown(""), Some(100)), "");
    assert_eq!(change(&shown(""), None), "");
    assert!(change(&shown("something"), Some(100)).contains("something"));
}

#[test]
fn test_files_that_may_not_be_shown_are_named_and_a_change_cannot_end_its_quote() {
    for limit in [None, Some(5000)] {
        let mut missing = BTreeMap::new();
        missing.insert("b.pem".to_string(), "holds a key".to_string());
        let text = change(
            &Shown {
                text: part("a.md", 1) + "+````\n",
                missing,
            },
            limit,
        );
        assert!(
            text.starts_with("`````diff\n")
                && text.contains("\n`````\n\nNOT SHOWN")
                && text.ends_with("- b.pem (holds a key)")
        );
    }
}

#[test]
fn test_the_deciding_agent_sees_what_is_missing_and_the_form() {
    let agents = base::agents();
    let codex = agents.get("codex").expect("codex agent");
    for written in [true, false] {
        let pull = pull();
        let patch: String = (0..6).map(|n| part(&format!("src/{n}.py"), 400)).collect();
        let text = judge(
            codex,
            &pull,
            "Codes",
            "Text",
            &shown(&patch),
            None,
            &json!({"type": "object"}),
            written,
            "",
            "",
        )
        .expect("judge prompt");
        assert!(text.len() < if written { 200_000 } else { 100_000 });
        assert!(!text
            .split("NOT SHOWN")
            .last()
            .expect("last")
            .contains("[... shortened ...]\n\n"));
        assert_eq!(
            text.matches("+++ b/src/").count(),
            if written { 4 } else { 2 }
        );
        assert!(text.contains("src/5.py, +400"));
        assert_eq!(text.contains("\"type\""), !written);
    }
}

#[test]
fn test_the_deciding_agent_gets_every_word_or_no_question() {
    let agents = base::agents();
    let codex = agents.get("codex").expect("codex agent");
    let pull = pull();
    for place in ["objective", "description", "body", "comment", "earlier"] {
        let ask = |size: usize| -> Result<String, Incomplete> {
            let long = format!(
                "{}but never for guests{}",
                "x ".repeat(size),
                " y".repeat(size)
            );
            let note = Comment {
                id: 1,
                url: "u".to_string(),
                path: "a.py".to_string(),
                line: None,
                body: if place == "comment" {
                    long.clone()
                } else {
                    String::new()
                },
                severity: None,
            };
            let review = Review {
                refused: false,
                body: if place == "body" {
                    long.clone()
                } else {
                    String::new()
                },
                comments: vec![note],
            };
            let objective = if place == "objective" {
                long.clone()
            } else {
                String::new()
            };
            let description = if place == "description" {
                long.clone()
            } else {
                String::new()
            };
            let earlier = if place == "earlier" {
                long.clone()
            } else {
                String::new()
            };
            judge(
                codex,
                &pull,
                &objective,
                &description,
                &shown(""),
                Some(&review),
                &json!({}),
                true,
                &earlier,
                "",
            )
        };
        assert!(ask(20_000).expect("fits").contains("but never for guests"));
        assert!(ask(60_000).is_err());
    }
}

#[test]
fn test_half_a_key_never_stays() {
    for start in 60..100 {
        let text = shorten(
            &format!("{} {} {}", "x".repeat(start), base::KEY, "y".repeat(100)),
            120,
        );
        assert!(!text.contains("AKIA"));
        assert!(text.len() <= 120);
    }
}

#[test]
fn test_bytes_that_are_no_text() {
    // Python turns the lone surrogate from surrogateescape into '?'; Rust strings
    // cannot hold it, and compat::decode_surrogate stands in with U+FFFD.
    let odd = compat::decode_surrogate(b"caf\xe9");
    assert_eq!(shorten(&odd, 100), "caf\u{fffd}");
    // A genuine U+FFFD is text and is not changed.
    assert_eq!(shorten("replacement: \u{fffd}", 100), "replacement: \u{fffd}");
}

#[test]
fn test_a_change_with_odd_bytes_and_a_key_can_be_shown() {
    let odd = compat::decode_surrogate(b"caf\xe9");
    let text = change(
        &shown(&format!(
            "{}+{} {}\n",
            part("src/a.py", 1),
            odd,
            base::KEY
        )),
        Some(5000),
    );
    assert!(text.contains("+caf\u{fffd} [key removed]\n"));
}

#[test]
fn test_a_senior_that_takes_over_knows_everything() {
    let contract = parse::<TaskContract>(json!({
        "objective": "Add a cache",
        "specification": "At most 10 entries.",
        "permitted_paths": ["src/**"]
    }))
    .expect("valid contract");
    let task: Task = parse(json!({
        "id": "t-1",
        "job_id": "j",
        "contract": contract,
        "state": "NEEDS_HELP",
        "reason": "after 3 attempts: red",
        "agent_id": "ada",
        "created_at": 0,
        "updated_at": 0
    }))
    .expect("valid task");
    let failed = CommandResult {
        run: "make test".to_string(),
        exit_code: 1,
        passed: false,
        seconds: 1.0,
        output_tail: "12 is not 10".to_string(),
    };
    let report = ValidationReport {
        passed: false,
        commit: None,
        violations: Vec::new(),
        commands: vec![failed],
        changed_paths: Vec::new(),
        needs_review: false,
        fingerprint: String::new(),
        patch_path: None,
    };
    let vera: AgentDef = parse(json!({
        "id": "vera",
        "role": "chief_architect",
        "provider": "claude",
        "model": "m",
        "responsibilities": "Plans."
    }))
    .expect("valid agent");
    let diff = "diff --git a/src/c.py b/src/c.py\n--- a/src/c.py\n+++ b/src/c.py\n@@ -0,0 +1 @@\n+size = 12\n";
    let text = rescue(
        &vera,
        &task,
        &shown(diff),
        Some(&report),
        "I give up.",
        &json!({"type": "object"}),
        &RescueOptions {
            fixed: vec!["make test".to_string()],
            advice: vec!["Look at src/c.py.".to_string(), "a".repeat(9000)],
            written: true,
            reason: "r".repeat(5000),
        },
    );
    in_order(
        &text,
        &[
            "after 3 attempts: red",
            "Advice did not help.",
            "At most 10 entries.",
            "+size = 12",
            "12 is not 10",
            "I give up.",
            "Advice that it got before:",
            "Look at src/c.py.",
            RESCUING,
            "These checks are the person's and have to stay:",
            "Your last answer could not be used: ",
        ],
    );
    assert!(!text.contains(&"a".repeat(3001)));
    assert!(!text.contains(&"r".repeat(2001)));
    assert!(!text.contains("JSON schema"));
    let short = rescue(
        &vera,
        &task,
        &shown(diff),
        None,
        "",
        &json!({"type": "object"}),
        &RescueOptions {
            fixed: Vec::new(),
            advice: Vec::new(),
            written: false,
            reason: String::new(),
        },
    );
    assert!(short.trim_end().ends_with("{\"type\": \"object\"}"));
    let without = short.replace(RESCUING, "");
    for absent in [
        "Advice",
        "are the person's",
        "last answer",
        "last words",
        "last check",
    ] {
        assert!(!without.contains(absent));
    }
}

#[test]
fn test_fixture_shorten() {
    let (input, expected) = fixture("shorten");
    let text = input["text"].as_str().expect("text");
    let limit = input["limit"].as_u64().expect("limit") as usize;
    assert_eq!(shorten(text, limit), expected);
}

#[test]
fn test_fixture_change() {
    let (input, expected) = fixture("change");
    let shown: Shown = parse_model(&input["shown"]);
    let limit = input["limit"].as_u64().map(|value| value as usize);
    assert_eq!(change(&shown, limit), expected);
}

#[test]
fn test_fixture_introduction() {
    let (input, expected) = fixture("introduction");
    let agent: AgentDef = parse_model(&input["agent"]);
    let colleagues: Vec<AgentDef> = parse_list(&input["colleagues"]);
    let written = input["written"].as_bool().expect("written");
    assert_eq!(introduction(&agent, &colleagues, written), expected);
}

#[test]
fn test_fixture_contract() {
    let (input, expected) = fixture("contract");
    let task: Task = parse_model(&input["task"]);
    assert_eq!(contract(&task), expected);
}

#[test]
fn test_fixture_work() {
    let (input, expected) = fixture("work");
    let agent: AgentDef = parse_model(&input["agent"]);
    let task: Task = parse_model(&input["task"]);
    let colleagues: Vec<AgentDef> = parse_list(&input["colleagues"]);
    let options_value = &input["options"];
    let results = options_value["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|item| {
            (
                item[0].as_str().expect("key").to_string(),
                item[1].as_str().expect("value").to_string(),
            )
        })
        .collect();
    let options = WorkOptions {
        resumed: options_value["resumed"].as_bool().expect("resumed"),
        written: options_value["written"].as_bool().expect("written"),
        reason: options_value["reason"].as_str().expect("reason").to_string(),
        messages: parse_list(&options_value["messages"]),
        decisions: parse_list(&options_value["decisions"]),
        results,
        report: parse_report(&options_value["report"]),
    };
    assert_eq!(work(&agent, &task, &colleagues, &options), expected);
}

#[test]
fn test_fixture_reply() {
    let (input, expected) = fixture("reply");
    let agent: AgentDef = parse_model(&input["agent"]);
    let colleagues: Vec<AgentDef> = parse_list(&input["colleagues"]);
    let messages: Vec<Message> = parse_list(&input["messages"]);
    let resumed = input["resumed"].as_bool().expect("resumed");
    let written = input["written"].as_bool().expect("written");
    assert_eq!(
        reply(&agent, &colleagues, &messages, resumed, written),
        expected
    );
}

#[test]
fn test_fixture_plan() {
    let (input, expected) = fixture("plan");
    let agent: AgentDef = parse_model(&input["agent"]);
    let task: Task = parse_model(&input["task"]);
    let written = input["written"].as_bool().expect("written");
    let reason = input["reason"].as_str().expect("reason");
    assert_eq!(
        plan(&agent, &task, &input["schema"], written, reason),
        expected
    );
}

#[test]
fn test_fixture_advice() {
    let (input, expected) = fixture("advice");
    let agent: AgentDef = parse_model(&input["agent"]);
    let subject: Task = parse_model(&input["subject"]);
    let shown: Shown = parse_model(&input["shown"]);
    let report = parse_report(&input["report"]);
    let said = input["said"].as_str().expect("said");
    let written = input["written"].as_bool().expect("written");
    assert_eq!(
        advice(
            &agent,
            &subject,
            &shown,
            report.as_ref(),
            said,
            &input["schema"],
            written
        ),
        expected
    );
}

#[test]
fn test_fixture_rescue() {
    let (input, expected) = fixture("rescue");
    let agent: AgentDef = parse_model(&input["agent"]);
    let subject: Task = parse_model(&input["subject"]);
    let shown: Shown = parse_model(&input["shown"]);
    let report = parse_report(&input["report"]);
    let said = input["said"].as_str().expect("said");
    let options_value = &input["options"];
    let options = RescueOptions {
        fixed: parse_strings(&options_value["fixed"]),
        advice: parse_strings(&options_value["advice"]),
        written: options_value["written"].as_bool().expect("written"),
        reason: options_value["reason"].as_str().expect("reason").to_string(),
    };
    assert_eq!(
        rescue(
            &agent,
            &subject,
            &shown,
            report.as_ref(),
            said,
            &input["schema"],
            &options
        ),
        expected
    );
}

#[test]
fn test_fixture_review() {
    let (input, expected) = fixture("review");
    let agent: AgentDef = parse_model(&input["agent"]);
    let subject: Task = parse_model(&input["subject"]);
    let shown: Shown = parse_model(&input["shown"]);
    let report = parse_report(&input["report"]);
    let written = input["written"].as_bool().expect("written");
    let remarks = input["remarks"].as_str().expect("remarks");
    assert_eq!(
        review(
            &agent,
            &subject,
            &shown,
            report.as_ref(),
            written,
            remarks
        )
        .expect("review prompt"),
        expected
    );
}

#[test]
fn test_fixture_judge() {
    let (input, expected) = fixture("judge");
    let agent: AgentDef = parse_model(&input["agent"]);
    let pull: Pull = parse_model(&input["pull"]);
    let objective = input["objective"].as_str().expect("objective");
    let description = input["description"].as_str().expect("description");
    let shown: Shown = parse_model(&input["shown"]);
    let review = if input["review"].is_null() {
        None
    } else {
        Some(parse_model::<Review>(&input["review"]))
    };
    let written = input["written"].as_bool().expect("written");
    let earlier = input["earlier"].as_str().expect("earlier");
    let reason = input["reason"].as_str().expect("reason");
    assert_eq!(
        judge(
            &agent,
            &pull,
            objective,
            description,
            &shown,
            review.as_ref(),
            &input["schema"],
            written,
            earlier,
            reason
        )
        .expect("judge prompt"),
        expected
    );
}
