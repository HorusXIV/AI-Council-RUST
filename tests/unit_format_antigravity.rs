use ai_council::adapters::formats::parse_antigravity;
use ai_council::models::Outcome;
use serde_json::{Value, json};

fn merged(base: Value, more: Value) -> Value {
    let mut base = base;
    if let (Some(target), Some(extra)) = (base.as_object_mut(), more.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    base
}

fn base_init() -> Value {
    json!({
        "cwd": "/empty",
        "agent": "office",
        "tools": [],
        "permission_mode": "strict",
    })
}

fn init_event() -> Value {
    json!({
        "event": "init",
        "conversation_id": "c",
        "init": base_init(),
    })
}

fn step_event() -> Value {
    json!({
        "event": "step_update",
        "step_update": {
            "step_index": 1,
            "state": "DONE",
            "step_type": "agent_response",
        },
    })
}

fn usage() -> Value {
    json!({
        "input_tokens": 100,
        "output_tokens": 20,
        "thinking_tokens": 30,
        "cache_read_tokens": 0,
        "total_tokens": 150,
    })
}

fn done() -> Value {
    json!({
        "status": "SUCCESS",
        "response": "{\"a\": 1}",
        "num_turns": 1,
        "usage": usage(),
    })
}

fn out(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| serde_json::to_string(event).expect("event JSON"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn result(more: Value) -> Value {
    json!({"event": "result", "result": merged(done(), more)})
}

fn step(update: Value) -> Value {
    json!({"event": "step_update", "step_update": update})
}

fn init(more: Value) -> Value {
    json!({
        "event": "init",
        "conversation_id": "c",
        "init": merged(base_init(), more),
    })
}

#[test]
fn test_an_answer() {
    let ends = [
        result(json!({})),
        merged(done(), json!({"event": "result"})),
    ];
    for end in ends {
        let output = format!(
            "a warning\n{}",
            out(&[init_event(), step_event(), json!({"event": "new"}), end])
        );
        let said = parse_antigravity(&output, 0);
        assert_eq!(
            (said.outcome, said.text.as_str(), said.structured),
            (Outcome::Ok, "{\"a\": 1}", Some(json!({"a": 1})))
        );
        assert_eq!(
            (
                said.usage.requests,
                said.usage.input_tokens,
                said.usage.output_tokens
            ),
            (1, 100, 50)
        );
        assert_eq!(
            (said.tools, said.r#unsafe, said.paid, said.detail),
            (
                Vec::<String>::new(),
                String::new(),
                Vec::<Option<f64>>::new(),
                String::new(),
            )
        );
    }
}

#[test]
fn test_no_token_is_forgotten() {
    let cases = [
        (
            json!({"input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 90, "total_tokens": 105}),
            (100, 5),
        ),
        (
            json!({"input_tokens": 100, "output_tokens": 5, "cache_read_tokens": 90, "total_tokens": 105}),
            (100, 5),
        ),
        (
            json!({"input_tokens": 100, "output_tokens": 5, "thinking_tokens": 7}),
            (100, 12),
        ),
        (json!({"input_tokens": "many", "total_tokens": -5}), (0, 0)),
        (Value::Null, (0, 0)),
    ];
    for (usage, expected) in cases {
        let said = parse_antigravity(&out(&[init_event(), result(json!({"usage": usage}))]), 0);
        assert_eq!(
            (
                said.usage.input_tokens,
                said.usage.output_tokens,
                said.usage.requests
            ),
            (expected.0, expected.1, 1)
        );
    }
}

#[test]
fn test_every_used_tool_is_named_once() {
    let cases: Vec<(Vec<Value>, Vec<&str>)> = vec![
        (
            vec![init(json!({"tools": ["read_file", "run_command"]}))],
            vec![],
        ),
        (
            vec![
                init_event(),
                step(json!({"step_type": "tool", "tool_name": "run_command"})),
            ],
            vec!["run_command"],
        ),
        (
            vec![
                init_event(),
                step(json!({"step_type": "x", "tool_info": {"name": "browse"}})),
            ],
            vec!["browse"],
        ),
        (
            vec![init_event(), step(json!({"step_type": "tool"}))],
            vec!["unknown tool"],
        ),
        (
            vec![
                init_event(),
                step(json!({"subagent_info": {"subagents": ["x"]}})),
            ],
            vec!["subagent"],
        ),
        (
            vec![
                init(json!({"tools": ["a", "b"]})),
                step(json!({"tool_name": "a"})),
                step(json!({"tool_name": "a"})),
            ],
            vec!["a"],
        ),
    ];
    for (events, tools) in cases {
        let mut all = events;
        all.push(result(json!({})));
        assert_eq!(parse_antigravity(&out(&all), 0).tools, tools);
    }
}

#[test]
fn test_an_answer_without_a_readable_list_of_tools_is_unsafe() {
    let firsts = [
        vec![],
        vec![init(json!({"tools": null}))],
        vec![init(json!({"tools": [1]}))],
        vec![json!({"event": "init"})],
    ];
    for mut first in firsts {
        first.push(result(json!({})));
        let said = parse_antigravity(&out(&first), 0);
        assert!(said.r#unsafe.contains("tools"));
    }
}

#[test]
fn test_only_the_strict_mode_is_safe() {
    let cases = [
        (json!("always-proceed"), "mode always-proceed"),
        (json!("request-review"), "mode request-review"),
        (Value::Null, "mode None"),
    ];
    for (mode, expected) in cases {
        let said = parse_antigravity(
            &out(&[init(json!({"permission_mode": mode})), result(json!({}))]),
            0,
        );
        assert!(said.r#unsafe.contains(expected));
    }
}

#[test]
fn test_only_our_agent_is_safe() {
    let cases = [
        (json!("default"), "agent default"),
        (Value::Null, "agent None"),
    ];
    for (agent, expected) in cases {
        let said = parse_antigravity(&out(&[init(json!({"agent": agent})), result(json!({}))]), 0);
        assert!(said.r#unsafe.contains(expected));
    }
}

#[test]
fn test_failures() {
    let cases = [
        (
            json!("RESOURCE_EXHAUSTED: Quota limit reached"),
            Outcome::Quota,
            "RESOURCE_EXHAUSTED: Quota limit reached",
        ),
        (
            json!("You exceeded your current quota"),
            Outcome::Quota,
            "You exceeded your current quota",
        ),
        (json!("rate limit"), Outcome::Quota, "rate limit"),
        (
            json!({"code": 429, "message": "slow down"}),
            Outcome::Quota,
            "slow down",
        ),
        (
            json!("authentication required"),
            Outcome::Auth,
            "authentication required",
        ),
        (
            json!("not signed in; run 'agy login'"),
            Outcome::Auth,
            "not signed in; run 'agy login'",
        ),
        (
            json!("authentication failed or timed out"),
            Outcome::Auth,
            "authentication failed or timed out",
        ),
        (json!({"code": 401, "message": "x"}), Outcome::Auth, "x"),
        (
            json!("The model is overloaded"),
            Outcome::Unavailable,
            "The model is overloaded",
        ),
        (
            json!({"code": 503, "message": "x"}),
            Outcome::Unavailable,
            "x",
        ),
        (
            json!("unknown model gemini-9"),
            Outcome::Error,
            "unknown model gemini-9",
        ),
        (
            json!("could not read 4290 files"),
            Outcome::Error,
            "could not read 4290 files",
        ),
    ];
    for (error, outcome, expected_detail) in cases {
        let said = parse_antigravity(
            &out(&[
                init_event(),
                result(json!({"status": "ERROR", "error": error})),
            ]),
            1,
        );
        assert_eq!(said.outcome, outcome);
        assert!(said.detail.contains(expected_detail));
    }
}

#[test]
fn test_only_success_is_an_answer() {
    let statuses = [
        json!("ERROR"),
        json!("CANCELED"),
        json!("INTERRUPTED"),
        json!("INVALID"),
        json!("WAITING"),
        json!("RUNNING"),
        Value::Null,
    ];
    for status in statuses {
        let said = parse_antigravity(&out(&[init_event(), result(json!({"status": status}))]), 0);
        assert_eq!(said.outcome, Outcome::Error);
    }
}

#[test]
fn test_the_form() {
    for text in [
        "{\"a\": 1}\n",
        "```json\n{\"a\": 1}\n```",
        "```\n{\"a\": 1}\n```\n",
    ] {
        let said = parse_antigravity(&out(&[init_event(), result(json!({"response": text}))]), 0);
        assert_eq!(said.structured, Some(json!({"a": 1})));
    }
}

#[test]
fn test_an_answer_in_another_form_is_none() {
    let texts = [
        json!(""),
        json!("Fine."),
        json!("[1]"),
        json!("{\"a\": 1}\n{\"a\": 1}"),
        json!("Here: {\"a\": 1}"),
        json!("{\"a\": "),
        Value::Null,
    ];
    for text in texts {
        let said = parse_antigravity(&out(&[init_event(), result(json!({"response": text}))]), 0);
        assert_eq!((said.outcome, said.structured), (Outcome::Error, None));
        assert!(said.detail.contains("form"));
    }
}

#[test]
fn test_every_turn_counts() {
    assert_eq!(
        parse_antigravity(&out(&[init_event(), result(json!({"num_turns": 4}))]), 0)
            .usage
            .requests,
        4
    );
}

#[test]
fn test_success_with_an_exit_code_is_none() {
    assert_eq!(
        parse_antigravity(&out(&[init_event(), result(json!({}))]), 1).outcome,
        Outcome::Error
    );
}

#[test]
fn test_no_result_at_all() {
    let cases = [
        (
            "Authentication required. Please visit the URL to log in:\n  https://x",
            Outcome::Auth,
        ),
        (
            "Error: not signed in; run 'program login' to sign in",
            Outcome::Auth,
        ),
        ("Segmentation fault", Outcome::Error),
        ("", Outcome::Error),
    ];
    for (output, outcome) in cases {
        let said = parse_antigravity(output, 1);
        assert_eq!(said.outcome, outcome);
        assert!(said.detail.contains(output));
        assert!(said.detail.contains("exit code 1"));
        assert_eq!(said.usage.requests, 0);
    }
}

#[test]
fn test_details_are_short() {
    let said = parse_antigravity(
        &out(&[
            init_event(),
            result(json!({"status": "ERROR", "error": "x".repeat(9000)})),
        ]),
        1,
    );
    assert!(said.detail.chars().count() <= 500);
}
