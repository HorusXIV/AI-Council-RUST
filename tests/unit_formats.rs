use ai_council::adapters::formats::{
    Allowance, antigravity_allowances, codex_allowances, complete_antigravity_allowances,
    complete_codex_allowances, parse_antigravity, parse_claude, parse_codex,
};
use ai_council::models::Outcome as O;
use ai_council::models::Usage;
use serde_json::{Value, json};

fn lines(events: &[Value]) -> String {
    let mut output = String::from("Warning: something\n");
    for event in events {
        output.push_str(&serde_json::to_string(event).expect("event JSON"));
        output.push('\n');
    }
    output.push_str("[1, 2]\n");
    output
}

fn merged(base: Value, more: Value) -> Value {
    let mut base = base;
    if let (Some(target), Some(extra)) = (base.as_object_mut(), more.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    base
}

fn allowance(name: &str, used: f64, resets_at: Option<f64>) -> Allowance {
    Allowance {
        name: name.to_string(),
        used,
        resets_at,
    }
}

fn init() -> Value {
    json!({
        "type": "system",
        "subtype": "init",
        "tools": ["StructuredOutput"],
        "mcp_servers": [],
        "model": "claude-opus",
    })
}

fn used_tokens() -> Value {
    json!({
        "input_tokens": 3,
        "cache_creation_input_tokens": 1000,
        "cache_read_input_tokens": 200,
        "output_tokens": 50,
    })
}

fn result(more: Value) -> Value {
    merged(
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "num_turns": 2,
            "result": "{}",
            "usage": used_tokens(),
        }),
        more,
    )
}

fn limit(info: Value) -> Value {
    json!({"type": "rate_limit_event", "rate_limit_info": info})
}

#[test]
fn test_claude_answers() {
    let said = parse_claude(
        &lines(&[
            init(),
            limit(json!({"status": "allowed", "utilization": 0.4})),
            json!({"type": "new"}),
            limit(
                json!({"status": "allowed_warning", "utilization": 0.8, "resetsAt": 1_798_550_000}),
            ),
            result(json!({"structured_output": {"ok": true}, "result": "yes"})),
        ]),
        0,
    );
    assert_eq!(
        (
            said.outcome,
            said.text.as_str(),
            said.structured,
            said.detail.as_str(),
            said.retry_at
        ),
        (O::Ok, "yes", Some(json!({"ok": true})), "", None)
    );
    assert_eq!(
        said.usage,
        Usage {
            requests: 2,
            input_tokens: 1203,
            output_tokens: 50,
        }
    );
    assert_eq!(said.tools, Vec::<String>::new());
    assert_eq!(
        said.allowances,
        vec![allowance("plan limit", 0.8, Some(1_798_550_000.0))]
    );
}

#[test]
fn test_claude_tells_what_is_left_of_each_window() {
    let windows = json!({
        "five_hour": {"utilization": 0.51, "resetsAt": 1_798_556_400, "status": "allowed"},
        "seven_day": {"utilization": 0.24, "resetsAt": 1_798_822_800, "status": "allowed"},
        "seven_day_opus": {"utilization": 0.3},
        "new": {"status": "allowed"},
        "other": null,
    });
    let event = limit(json!({
        "status": "allowed",
        "rateLimitType": "five_hour",
        "overageStatus": "rejected",
        "isUsingOverage": false,
        "resetsAt": 1_798_556_400,
        "unifiedWindows": windows,
    }));
    let said = parse_claude(&lines(&[init(), event, result(json!({}))]), 0);
    assert_eq!(said.outcome, O::Ok);
    assert_eq!(
        said.allowances,
        vec![
            allowance("5 hours", 0.51, Some(1_798_556_400.0)),
            allowance("7 days", 0.24, Some(1_798_822_800.0)),
            allowance("seven day opus", 0.3, None),
        ]
    );
}

#[test]
fn test_claude_reports_the_tools_it_has() {
    let init = merged(
        init(),
        json!({
            "tools": ["Bash", "StructuredOutput", "Read"],
            "mcp_servers": [{"name": "mail", "status": "x"}],
        }),
    );
    assert_eq!(
        parse_claude(&lines(&[init, result(json!({}))]), 0).tools,
        vec!["Bash", "Read", "mcp:mail"]
    );
}

#[test]
fn test_claude_has_to_say_clearly_which_tools_there_are() {
    let parts = [
        json!({"tools": null}),
        json!({"tools": "Bash"}),
        json!({"tools": [{"name": "Bash"}]}),
        json!({"mcp_servers": "x"}),
    ];
    for part in parts {
        let said = parse_claude(&lines(&[merged(init(), part), result(json!({}))]), 0);
        assert!(said.r#unsafe.contains("which tools"));
    }
    let mut without_tools = init();
    without_tools.as_object_mut().unwrap().remove("tools");
    let said = parse_claude(&lines(&[without_tools, result(json!({}))]), 0);
    assert!(said.r#unsafe.contains("which tools"));
    assert_eq!(
        parse_claude(&lines(&[init(), result(json!({}))]), 0).r#unsafe,
        ""
    );
}

#[test]
fn test_a_second_start_does_not_hide_the_tools_of_the_first() {
    let said = parse_claude(
        &lines(&[
            merged(init(), json!({"tools": ["Bash"]})),
            init(),
            result(json!({})),
        ]),
        0,
    );
    assert_eq!(said.tools, vec!["Bash"]);
    let repeated = parse_claude(
        &lines(&[
            merged(
                init(),
                json!({"tools": ["Bash", "Bash"], "mcp_servers": [{"name": "mail"}, {"name": "mail"}]}),
            ),
            merged(init(), json!({"tools": ["Bash", "Read"]})),
            result(json!({})),
        ]),
        0,
    );
    assert_eq!(repeated.tools, vec!["Bash", "mcp:mail", "Read"]);
}

#[test]
fn test_claude_reports_the_tools_it_used() {
    let blocks = vec![
        json!({"type": "text", "text": "x"}),
        json!({"type": "tool_use", "name": "StructuredOutput"}),
        json!({"type": "tool_use", "name": "Web"}),
    ];
    let used = json!({"type": "assistant", "message": {"content": blocks}});
    assert_eq!(
        parse_claude(&lines(&[init(), used.clone(), used, result(json!({}))]), 0).tools,
        vec!["Web"]
    );
}

#[test]
fn test_claude_is_only_used_if_it_is_known_to_be_safe() {
    let cases = [
        (vec![init()], ""),
        (vec![merged(init(), json!({"apiKeySource": "none"}))], ""),
        (
            vec![merged(init(), json!({"apiKeySource": "user"}))],
            "Claude used an API key (user), which costs extra",
        ),
        (vec![], "the program did not say which tools it had"),
    ];
    for (start, unsafe_reason) in cases {
        let mut events = start;
        events.push(result(json!({})));
        let said = parse_claude(&lines(&events), 0);
        assert!(
            said.r#unsafe.starts_with(unsafe_reason)
                && said.r#unsafe.is_empty() == unsafe_reason.is_empty()
        );
    }
}

#[test]
fn test_a_failed_start_of_claude_is_not_unsafe() {
    assert_eq!(parse_claude("no such option", 1).r#unsafe, "");
}

#[test]
fn test_codex_reports_tools_that_it_only_began_to_use() {
    for event in ["item.started", "item.updated", "item.completed"] {
        let used = json!({"type": event, "item": {"type": "command_execution"}});
        let answer = json!({
            "type": "item.completed",
            "item": {"type": "agent_message", "text": "{}"},
        });
        let begun = json!({
            "type": "item.started",
            "item": {"type": "agent_message", "text": "unfinished"},
        });
        let said = parse_codex(
            &lines(&[
                used.clone(),
                used,
                answer,
                begun,
                json!({"type": "turn.completed"}),
            ]),
            0,
        );
        assert_eq!(said.tools, vec!["command_execution"]);
        assert_eq!(said.text, "{}");
    }
}

#[test]
fn test_claude_fails() {
    let cases: Vec<(Vec<Value>, i64, O, String, Option<f64>)> = vec![
        (
            vec![
                limit(json!({"status": "rejected", "resetsAt": 1_798_550_000})),
                result(json!({"is_error": true, "result": "limit"})),
            ],
            1,
            O::Quota,
            "usage limit reached".to_string(),
            Some(1_798_550_000.0),
        ),
        (
            vec![
                limit(json!({"status": "rejected", "resetsAt": 1_798_550_000_000u64})),
                result(json!({"is_error": true})),
            ],
            1,
            O::Quota,
            "usage limit reached".to_string(),
            Some(1_798_550_000.0),
        ),
        (
            vec![
                limit(json!({"status": "rejected", "errorCode": "credits_required"})),
                result(json!({"is_error": true})),
            ],
            1,
            O::Quota,
            "the included usage is used up; more would cost extra".to_string(),
            None,
        ),
        (
            vec![
                limit(
                    json!({"status": "allowed", "isUsingOverage": true, "resetsAt": 1_798_550_000}),
                ),
                result(json!({})),
            ],
            0,
            O::Quota,
            "the included usage is used up; more would cost extra".to_string(),
            Some(1_798_550_000.0),
        ),
        (
            vec![result(json!({"is_error": true, "api_error_status": 429}))],
            1,
            O::Quota,
            "usage limit reached".to_string(),
            None,
        ),
        (
            vec![
                json!({"type": "assistant", "error": "billing_error"}),
                result(json!({"is_error": true})),
            ],
            1,
            O::Quota,
            "usage limit reached".to_string(),
            None,
        ),
        (
            vec![
                json!({"type": "assistant", "error": "authentication_failed"}),
                result(json!({"is_error": true, "result": "Please run /login"})),
            ],
            1,
            O::Auth,
            "Please run /login".to_string(),
            None,
        ),
        (
            vec![result(
                json!({"is_error": true, "api_error_status": 403, "result": "no"}),
            )],
            0,
            O::Auth,
            "no".to_string(),
            None,
        ),
        (
            vec![result(
                json!({"is_error": true, "api_error_status": 529, "result": "busy"}),
            )],
            1,
            O::Unavailable,
            "busy".to_string(),
            None,
        ),
        (
            vec![
                json!({"type": "assistant", "error": "server_error"}),
                result(json!({"is_error": true, "result": "x".repeat(900)})),
            ],
            1,
            O::Unavailable,
            "x".repeat(500),
            None,
        ),
        (
            vec![result(
                json!({"is_error": true, "api_error_status": 400, "result": "API Error: 400"}),
            )],
            1,
            O::Error,
            "API Error: 400".to_string(),
            None,
        ),
        (
            vec![result(json!({
                "subtype": "error_during_execution",
                "result": null,
                "errors": ["a", "b"],
            }))],
            0,
            O::Error,
            "a; b".to_string(),
            None,
        ),
        (
            vec![result(json!({"result": "fine"}))],
            1,
            O::Error,
            "fine".to_string(),
            None,
        ),
    ];
    for (index, (events, code, outcome, detail, retry_at)) in cases.into_iter().enumerate() {
        let mut all = vec![init()];
        all.extend(events);
        let said = parse_claude(&lines(&all), code);
        assert_eq!(
            (said.outcome, said.detail, said.retry_at),
            (outcome, detail.to_string(), retry_at),
            "case {index}"
        );
    }
}

#[test]
fn test_claude_recovers_from_an_error() {
    for error in [
        "overloaded",
        "rate_limit",
        "server_error",
        "authentication_failed",
    ] {
        let said = parse_claude(
            &lines(&[
                init(),
                json!({"type": "assistant", "error": error}),
                result(json!({"result": "yes"})),
            ]),
            0,
        );
        assert_eq!(said.outcome, O::Ok, "error {error}");
    }
}

#[test]
fn test_claude_answers_that_cost_extra_are_not_taken() {
    let said = parse_claude(
        &lines(&[
            init(),
            limit(json!({"status": "rejected"})),
            result(json!({"result": "yes"})),
        ]),
        0,
    );
    assert_eq!(said.outcome, O::Quota);
}

#[test]
fn test_claude_without_a_result() {
    let said = parse_claude("error: unknown option --x", 1);
    assert_eq!(
        (said.outcome, said.detail),
        (
            O::Error,
            "Claude ended with exit code 1: error: unknown option --x".to_string()
        )
    );
    assert_eq!(parse_claude("", 0).outcome, O::Error);
}

fn start() -> Vec<Value> {
    vec![
        json!({"type": "thread.started", "thread_id": "t"}),
        json!({"type": "turn.started"}),
    ]
}

fn done() -> Value {
    json!({
        "type": "turn.completed",
        "usage": {"input_tokens": 900, "cached_input_tokens": 800, "output_tokens": 40},
    })
}

fn item(kind: &str, more: Value) -> Value {
    json!({
        "type": "item.completed",
        "item": merged(json!({"id": "i", "type": kind}), more),
    })
}

fn failed(message: &str) -> Value {
    json!({"type": "turn.failed", "error": {"message": message}})
}

fn events_with_start(tail: Vec<Value>) -> String {
    let mut events = start();
    events.extend(tail);
    lines(&events)
}

#[test]
fn test_codex_answers() {
    let said = parse_codex(
        &events_with_start(vec![
            item("reasoning", json!({"text": "hm"})),
            item("error", json!({"message": "metadata"})),
            item("agent_message", json!({"text": "wait"})),
            item("agent_message", json!({"text": "{\"ok\": true}"})),
            json!({"type": "error", "message": "reconnecting"}),
            done(),
        ]),
        0,
    );
    assert_eq!(
        (
            said.outcome,
            said.text.as_str(),
            said.structured,
            said.detail.as_str()
        ),
        (O::Ok, "{\"ok\": true}", Some(json!({"ok": true})), "")
    );
    assert_eq!(
        said.usage,
        Usage {
            requests: 1,
            input_tokens: 900,
            output_tokens: 40,
        }
    );
    assert_eq!(said.tools, Vec::<String>::new());
}

#[test]
fn test_codex_text_that_is_no_object_and_tools_it_used() {
    let said = parse_codex(
        &events_with_start(vec![
            item("command_execution", json!({"command": "ls"})),
            item("command_execution", json!({})),
            item("mcp_tool_call", json!({})),
            item("agent_message", json!({"text": "[1] fine"})),
            done(),
        ]),
        0,
    );
    assert_eq!(said.text, "[1] fine");
    assert_eq!(said.structured, None);
    assert_eq!(said.tools, vec!["command_execution", "mcp_tool_call"]);
}

#[test]
fn test_codex_fails() {
    let cases = [
        ("You've hit your usage limit. Try again later.", O::Quota),
        (
            "exceeded retry limit, last status: 429 Too Many Requests",
            O::Quota,
        ),
        ("unexpected status 401 Unauthorized", O::Auth),
        ("Please log in again", O::Auth),
        ("unexpected status 503 Service Unavailable", O::Unavailable),
        ("Selected model is at capacity", O::Unavailable),
        ("stream disconnected: Connection reset", O::Unavailable),
        ("invalid schema", O::Error),
    ];
    for (message, outcome) in cases {
        let wrapped = serde_json::to_string(&json!({
            "type": "error",
            "error": {"type": "x", "message": message},
        }))
        .expect("wrapped JSON");
        for candidate in [message.to_string(), wrapped] {
            let said = parse_codex(
                &events_with_start(vec![
                    json!({"type": "error", "message": "first"}),
                    failed(&candidate),
                ]),
                1,
            );
            assert_eq!(
                (said.outcome, said.detail.as_str(), said.retry_at),
                (outcome, message, None),
                "message {message}"
            );
        }
    }
}

#[test]
fn test_codex_ends_early() {
    let said = parse_codex("error: unexpected argument", 2);
    assert_eq!(
        (said.outcome, said.detail.as_str()),
        (
            O::Error,
            "Codex ended with exit code 2: error: unexpected argument"
        )
    );
    assert_eq!(
        parse_codex(
            &events_with_start(vec![item("agent_message", json!({"text": "half"}))]),
            0
        )
        .outcome,
        O::Error
    );
    assert_eq!(
        parse_codex(
            &events_with_start(vec![item("agent_message", json!({"text": "x"})), done(),]),
            1
        )
        .outcome,
        O::Error
    );
}

fn window(used: i64, minutes: Option<i64>, resets: Option<i64>) -> Value {
    json!({
        "usedPercent": used,
        "windowDurationMins": minutes,
        "resetsAt": resets,
    })
}

#[test]
fn test_codex_allowances() {
    let found = json!({
        "ordinaryUsageAllowed": true,
        "rateLimits": {
            "primary": window(10, Some(300), Some(1_798_551_263)),
            "secondary": window(2, Some(10080), None),
            "rateLimitReachedType": null,
            "credits": {"hasCredits": false},
        },
    });
    assert_eq!(
        codex_allowances(&found),
        (
            vec![
                allowance("5 hours", 0.1, Some(1_798_551_263.0)),
                allowance("7 days", 0.02, None),
            ],
            true,
        )
    );
    let mut names = Vec::new();
    for minutes in [Some(60), Some(90), Some(1440), None] {
        let result = json!({"rateLimits": {"primary": window(1, minutes, None)}});
        names.push(codex_allowances(&result).0[0].name.clone());
    }
    assert_eq!(names, vec!["1 hour", "90 minutes", "1 day", "primary"]);
}

#[test]
fn test_codex_limit_is_reached() {
    let cases = [
        json!({"ordinaryUsageAllowed": false, "rateLimits": {}}),
        json!({"rateLimits": {"rateLimitReachedType": "primary"}}),
        json!({
            "ordinaryUsageAllowed": true,
            "rateLimits": {"primary": window(120, Some(300), None), "secondary": null},
        }),
    ];
    for (index, found) in cases.iter().enumerate() {
        assert!(!codex_allowances(found).1, "case {index}");
    }
}

#[test]
fn test_codex_says_nothing() {
    assert_eq!(codex_allowances(&json!({})), (vec![], true));
    assert_eq!(
        codex_allowances(&json!({"ordinaryUsageAllowed": null, "rateLimits": null})),
        (vec![], true)
    );
}

#[test]
fn test_antigravity_allowances() {
    let buckets = vec![
        json!({
            "id": "gemini",
            "window": "5h",
            "remaining_fraction": 0.25,
            "reset_time": "2026-12-29T15:00:00Z",
        }),
        json!({"id": "other", "remaining_fraction": 1}),
        json!({"id": "unknown"}),
    ];
    let report = json!({
        "command": {
            "data": {
                "groups": [
                    {"buckets": buckets[..1]},
                    {},
                    {"buckets": buckets[1..]},
                ],
            },
        },
    });
    assert_eq!(
        antigravity_allowances(&report),
        vec![
            allowance("gemini (5h)", 0.75, Some(1_798_556_400.0)),
            allowance("other", 0.0, None),
        ]
    );
    assert_eq!(antigravity_allowances(&json!({"command": {}})), vec![]);
}

#[test]
fn test_complete_allowances_check_every_part() {
    let report = json!({
        "ordinaryUsageAllowed": true,
        "rateLimits": {
            "primary": {
                "usedPercent": 1,
                "windowDurationMins": 300,
                "resetsAt": 4_000_000_000u64,
            },
            "secondary": null,
        },
    });
    let (found, allowed) = complete_codex_allowances(&report).expect("clear report");
    assert_eq!(
        found,
        vec![allowance("5 hours", 0.01, Some(4_000_000_000.0))]
    );
    assert!(allowed);
    assert!(complete_codex_allowances(&merged(report.clone(), json!({"credits": {}}))).is_ok());

    let unclear = [
        json!({}),
        json!({"rateLimits": report["rateLimits"]}),
        json!({"ordinaryUsageAllowed": true}),
        merged(report.clone(), json!({"ordinaryUsageAllowed": "false"})),
        merged(report.clone(), json!({"ordinaryUsageAllowed": null})),
        merged(report.clone(), json!({"rateLimits": null})),
        merged(
            report.clone(),
            json!({"rateLimits": {"primary": null, "secondary": null}}),
        ),
        merged(
            report.clone(),
            json!({"rateLimits": {"primary": {"usedPercent": "few", "windowDurationMins": 300}}}),
        ),
        merged(
            report.clone(),
            json!({"rateLimits": {"primary": {"usedPercent": -1, "windowDurationMins": 300}}}),
        ),
        merged(
            report.clone(),
            json!({"rateLimits": {"primary": {"usedPercent": 1, "windowDurationMins": null}}}),
        ),
        merged(
            report.clone(),
            json!({"rateLimits": {"primary": report["rateLimits"]["primary"], "secondary": {}}}),
        ),
        merged(
            report.clone(),
            json!({"rateLimits": {
                "primary": {"usedPercent": 95, "windowDurationMins": 300},
                "secondary": report["rateLimits"]["primary"],
            }}),
        ),
    ];
    for (index, answer) in unclear.iter().enumerate() {
        assert!(
            complete_codex_allowances(answer).is_err(),
            "unclear codex report {index}"
        );
    }

    let agy = json!({
        "command": {"data": {"groups": [{"buckets": [
            {"id": "gemini", "window": "5h", "remaining_fraction": 0.25, "reset_time": "2026-12-29T15:00:00Z"},
        ]}]}},
    });
    assert_eq!(
        complete_antigravity_allowances(&agy).expect("clear report"),
        vec![allowance("gemini (5h)", 0.75, Some(1_798_556_400.0))]
    );
    let unclear_agy = [
        json!([]),
        json!({}),
        json!({"command": {}}),
        json!({"command": {"data": {}}}),
        json!({"command": {"data": {"groups": []}}}),
        json!({"command": {"data": {"groups": [{"buckets": []}]}}}),
        json!({"command": {"data": {"groups": [{"buckets": [{"remaining_fraction": 0.5}]}]}}}),
        json!({"command": {"data": {"groups": [{"buckets": [{"id": "", "remaining_fraction": 0.5}]}]}}}),
        json!({"command": {"data": {"groups": [{"buckets": [{"id": "a", "remaining_fraction": 1.5}]}]}}}),
        json!({"command": {"data": {"groups": [{"buckets": [{"id": "a", "remaining_fraction": 0.5, "reset_time": "soon"}]}]}}}),
        json!({"command": {"data": {"groups": [{"buckets": [
            {"id": "a", "remaining_fraction": 0.5}, {"id": "a", "remaining_fraction": 0.6},
        ]}]}}}),
    ];
    for (index, answer) in unclear_agy.iter().enumerate() {
        assert!(
            complete_antigravity_allowances(answer).is_err(),
            "unclear antigravity report {index}"
        );
    }
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(entries) => {
            let mut keys: Vec<&String> = entries.keys().collect();
            keys.sort();
            let mut sorted = serde_json::Map::new();
            for key in keys {
                sorted.insert(key.clone(), canonical(&entries[key]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

#[test]
fn test_matches_the_reference_outputs() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/formats/reference.json"))
        .expect("fixture JSON");

    for case in fixture["parsed"].as_array().expect("parsed cases") {
        let output = case["output"].as_str().expect("output");
        let exit_code = case["exit_code"].as_i64().expect("exit code");
        let said = match case["function"].as_str().expect("function") {
            "parse_claude" => parse_claude(output, exit_code),
            "parse_codex" => parse_codex(output, exit_code),
            "parse_antigravity" => parse_antigravity(output, exit_code),
            other => panic!("unknown function {other}"),
        };
        assert_eq!(
            canonical(&serde_json::to_value(&said).expect("said JSON")),
            canonical(&case["said"]),
            "parsed output {output:?}"
        );
    }

    for case in fixture["codex_allowances"]
        .as_array()
        .expect("codex allowances")
    {
        let (found, allowed) = codex_allowances(&case["input"]);
        let actual = json!({"allowances": found, "allowed": allowed});
        let expected = json!({"allowances": case["allowances"], "allowed": case["allowed"]});
        assert_eq!(
            canonical(&actual),
            canonical(&expected),
            "codex input {}",
            case["input"]
        );
    }

    for case in fixture["antigravity_allowances"]
        .as_array()
        .expect("antigravity allowances")
    {
        let found = antigravity_allowances(&case["input"]);
        let actual = json!({"allowances": found});
        let expected = json!({"allowances": case["allowances"]});
        assert_eq!(
            canonical(&actual),
            canonical(&expected),
            "antigravity input {}",
            case["input"]
        );
    }

    for case in fixture["complete_codex"]
        .as_array()
        .expect("complete codex")
    {
        if case["ok"].as_bool().expect("ok") {
            let (found, allowed) =
                complete_codex_allowances(&case["input"]).expect("complete codex");
            let actual = json!({"allowances": found, "allowed": allowed});
            let expected = json!({"allowances": case["allowances"], "allowed": case["allowed"]});
            assert_eq!(
                canonical(&actual),
                canonical(&expected),
                "complete codex {}",
                case["input"]
            );
        } else {
            assert!(
                complete_codex_allowances(&case["input"]).is_err(),
                "complete codex should fail {}",
                case["input"]
            );
        }
    }

    for case in fixture["complete_antigravity"]
        .as_array()
        .expect("complete antigravity")
    {
        if case["ok"].as_bool().expect("ok") {
            let found =
                complete_antigravity_allowances(&case["input"]).expect("complete antigravity");
            let actual = json!({"allowances": found});
            let expected = json!({"allowances": case["allowances"]});
            assert_eq!(
                canonical(&actual),
                canonical(&expected),
                "complete antigravity {}",
                case["input"]
            );
        } else {
            assert!(
                complete_antigravity_allowances(&case["input"]).is_err(),
                "complete antigravity should fail {}",
                case["input"]
            );
        }
    }
}
