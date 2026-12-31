mod common;

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::rc::Rc;

use ai_council::adapters::formats::Allowance;
use ai_council::adapters::written::{WrittenOptions, CLAUDE, CODEX, RESERVE};
use ai_council::compat;
use ai_council::models::{now, Outcome, Usage};
use ai_council::security::sandbox::Limits;
use common::base;
use common::fake_programs::{claude, codex, codex_with, setup, Setup, TurnOptions};
use serde_json::{json, Map, Value};

fn skip(reason: &str) {
    use std::io::Write;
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

fn merge(base: Value, more: Value) -> Value {
    let mut merged = base;
    if let (Value::Object(target), Value::Object(extra)) = (&mut merged, more) {
        for (key, value) in extra {
            target.insert(key, value);
        }
    }
    merged
}

fn replace_bwrap(setup: &Setup, script: &str) {
    let file = setup.bin.join("bwrap");
    fs::write(&file, format!("#!/bin/sh\n{script}\n")).expect("write bwrap");
    let mut permissions = fs::metadata(&file).expect("stat bwrap").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&file, permissions).expect("make bwrap executable");
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_paid_key_is_noticed_and_not_used_again() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let said: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let pushed = Rc::clone(&said);
    let options = WrittenOptions {
        distrust: Rc::new(move |reason| pushed.borrow_mut().push(reason.to_string())),
        ..Default::default()
    };
    let mut answer = claude(json!("yes"), &[], &[]);
    answer["events"][0]["apiKeySource"] = json!("ANTHROPIC_API_KEY");
    let (result, _) = setup
        .consult_with(&CLAUDE, &[answer], TurnOptions::default(), None, options)
        .await;
    assert_eq!((result.outcome, result.text.as_str()), (Outcome::Error, ""));
    assert_eq!(*said.borrow(), vec![result.detail.clone()]);
    assert!(result.detail.contains("costs extra"), "{}", result.detail);
}

#[tokio::test(flavor = "current_thread")]
async fn test_what_is_left_counts_before_every_single_call() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let known: Rc<RefCell<Vec<Allowance>>> = Rc::new(RefCell::new(Vec::new()));
    let known_save = Rc::clone(&known);
    let save: Rc<dyn Fn(&[Allowance])> =
        Rc::new(move |found| *known_save.borrow_mut() = found.to_vec());
    let known_read = Rc::clone(&known);
    let allowances: Rc<dyn Fn() -> Vec<Allowance>> =
        Rc::new(move || known_read.borrow().clone());
    let mut first = claude(json!(null), &["src/a.py"], &[]);
    let window = json!({
        "unifiedWindows": {
            "five_hour": {"utilization": 0.96, "resetsAt": now() + 600.0}
        }
    });
    first["events"].as_array_mut().unwrap().insert(
        1,
        json!({
            "type": "rate_limit_event",
            "rate_limit_info": merge(json!({"status": "allowed"}), window),
        }),
    );
    let options = WrittenOptions {
        allowances,
        save,
        ..Default::default()
    };
    let (result, calls) = setup
        .consult_with(
            &CLAUDE,
            &[first, claude(json!("paid extra"), &[], &[])],
            TurnOptions::default(),
            None,
            options,
        )
        .await;
    assert_eq!(
        (result.outcome, result.usage.requests, calls.len()),
        (Outcome::Quota, 1, 1),
        "{}",
        result.detail
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_no_call_without_time() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let (result, calls) = setup
        .consult_with(
            &CODEX,
            &[codex(json!("late"), &[])],
            TurnOptions {
                timeout: 0.0,
                ..Default::default()
            },
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!((result.outcome, calls.len()), (Outcome::Timeout, 0));
}

#[tokio::test(flavor = "current_thread")]
async fn test_limits_end_the_turn_and_are_remembered() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let reset = now() + 600.0;
    let limit = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {"status": "rejected", "resetsAt": reset, "utilization": 1}
    });
    let seen: Rc<RefCell<Vec<Vec<Allowance>>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_save = Rc::clone(&seen);
    let save: Rc<dyn Fn(&[Allowance])> =
        Rc::new(move |found| seen_save.borrow_mut().push(found.to_vec()));
    let mut answer = claude(json!("paid extra"), &[], &[]);
    answer["events"].as_array_mut().unwrap().insert(1, limit);
    let options = WrittenOptions {
        save,
        ..Default::default()
    };
    let (result, _) = setup
        .consult_with(&CLAUDE, &[answer], TurnOptions::default(), None, options)
        .await;
    assert_eq!(
        (result.outcome, result.retry_at, result.text.as_str()),
        (Outcome::Quota, Some(reset), "")
    );
    assert_eq!(
        *seen.borrow(),
        vec![vec![Allowance {
            name: "plan limit".to_string(),
            used: 1.0,
            resets_at: Some(reset),
        }]]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_no_call_when_the_allowance_is_nearly_used() {
    if !sandbox_ready() {
        return;
    }
    for (left, asked) in [(600.0, 0usize), (-600.0, 1usize)] {
        let setup = setup();
        let known = vec![
            Allowance {
                name: "5 hours".to_string(),
                used: RESERVE,
                resets_at: Some(now() + left),
            },
            Allowance {
                name: "7 days".to_string(),
                used: 0.1,
                resets_at: None,
            },
        ];
        let known_read = known.clone();
        let options = WrittenOptions {
            allowances: Rc::new(move || known_read.clone()),
            ..Default::default()
        };
        let (result, calls) = setup
            .consult_with(
                &CODEX,
                &[codex(json!("yes"), &[])],
                TurnOptions::default(),
                None,
                options,
            )
            .await;
        assert_eq!(calls.len(), asked, "left={left}");
        if asked == 0 {
            assert_eq!(
                (result.outcome, result.retry_at),
                (Outcome::Quota, known[0].resets_at)
            );
            assert_eq!(result.detail, "95% of the allowance for 5 hours is used");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_program_that_hangs_or_breaks() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let mut more = Map::new();
    more.insert("sleep".to_string(), json!(30));
    let (result, _) = setup
        .consult_with(
            &CODEX,
            &[codex_with(json!("late"), &[], more)],
            TurnOptions {
                timeout: 1.5,
                ..Default::default()
            },
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(
        (
            result.outcome,
            result.usage.input_tokens,
            result.text.as_str()
        ),
        (Outcome::Timeout, 10, "")
    );
    fs::remove_file(setup.logins.join("codex").join("calls.jsonl"))
        .expect("remove calls");
    let answer = json!({"events": ["what"], "exit": 3});
    let (result, _) = setup
        .consult_with(
            &CODEX,
            &[answer],
            TurnOptions::default(),
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(result.outcome, Outcome::Error);
    assert_eq!(result.detail.chars().take(28).collect::<String>(), "Codex ended with exit code 3");
}

#[tokio::test(flavor = "current_thread")]
async fn test_what_a_program_did_before_it_hung_counts() {
    if !sandbox_ready() {
        return;
    }
    let cases = vec![
        (
            &*CLAUDE,
            json!({"type": "system", "subtype": "init", "tools": [], "apiKeySource": "managed key"}),
            "costs extra",
        ),
        (
            &*CLAUDE,
            json!({"type": "system", "subtype": "init", "tools": ["Bash"]}),
            "tools: Bash",
        ),
        (
            &*CODEX,
            json!({"type": "item.started", "item": {"type": "command_execution"}}),
            "tools: command_execution",
        ),
    ];
    for (program, event, why) in cases {
        let setup = setup();
        let said: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let pushed = Rc::clone(&said);
        let options = WrittenOptions {
            distrust: Rc::new(move |reason| pushed.borrow_mut().push(reason.to_string())),
            ..Default::default()
        };
        let answer = json!({"events": [event], "sleep": 30});
        let (result, _) = setup
            .consult_with(
                program,
                &[answer],
                TurnOptions {
                    timeout: 1.5,
                    ..Default::default()
                },
                None,
                options,
            )
            .await;
        assert_eq!(
            (
                result.outcome,
                result.usage.requests,
                said.borrow().len()
            ),
            (Outcome::Timeout, 1, 1),
            "why={why}"
        );
        let said = said.borrow();
        assert!(said[0].contains(why), "why={why}: {}", said[0]);
        assert!(
            result.detail.contains(why),
            "why={why}: {}",
            result.detail
        );
    }
}

const HEAD: &str = r#"{"type": "system", "subtype": "init", "tools": [], "apiKeySource": "none"}"#;
const FINE: &str = r#"{"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "isUsingOverage": false}}"#;

#[tokio::test(flavor = "current_thread")]
async fn test_nothing_more_is_sent_after_paid_usage() {
    if !sandbox_ready() {
        return;
    }
    let cases: Vec<(Vec<Option<f64>>, Value)> = vec![
        (vec![Some(600.0)], json!({"sleep": 30})),
        (vec![Some(600.0)], json!({"exit": 1})),
        (vec![Some(600.0)], json!({})),
        (vec![None], json!({"sleep": 30})),
        (vec![None], json!({"exit": 1})),
        (vec![None], json!({})),
        (vec![Some(600.0), None], json!({"sleep": 30})),
        (vec![Some(600.0), None], json!({})),
        (vec![None, Some(600.0)], json!({})),
        (vec![Some(600.0), Some(900.0)], json!({})),
        (vec![Some(900.0), Some(600.0)], json!({})),
        (vec![Some(-5.0)], json!({})),
        (vec![Some(-5.0), Some(600.0)], json!({})),
    ];
    for (ends, ending) in cases {
        let setup = setup();
        let said: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let pushed = Rc::clone(&said);
        let options = WrittenOptions {
            distrust: Rc::new(move |reason| pushed.borrow_mut().push(reason.to_string())),
            ..Default::default()
        };
        let start = compat::round_half_even(now()) as f64;
        let paid: Vec<Value> = ends
            .iter()
            .map(|end| {
                let mut info = json!({"status": "allowed_warning", "isUsingOverage": true});
                if let Some(end) = end {
                    if *end != 0.0 {
                        info["resetsAt"] = json!(start + end);
                    }
                }
                json!({"type": "rate_limit_event", "rate_limit_info": info})
            })
            .collect();
        let mut events = vec![
            serde_json::from_str::<Value>(HEAD).unwrap(),
        ];
        events.extend(paid);
        events.push(serde_json::from_str::<Value>(FINE).unwrap());
        if ending.as_object().map(|map| map.is_empty()).unwrap_or(true) {
            let basic = claude(json!("paid"), &[], &[]);
            events.extend(
                basic["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .skip(1)
                    .cloned(),
            );
        }
        let answer = merge(json!({"events": events}), ending.clone());
        let timeout = if ending.get("sleep").is_some() {
            1.5
        } else {
            30.0
        };
        let (result, _) = setup
            .consult_with(
                &CLAUDE,
                &[answer],
                TurnOptions {
                    timeout,
                    ..Default::default()
                },
                None,
                options,
            )
            .await;
        assert_eq!(
            (
                result.outcome,
                result.usage.requests,
                result.text.as_str()
            ),
            (Outcome::Quota, 1, ""),
            "ends={ends:?} ending={ending}"
        );
        if ends.iter().all(|end| matches!(end, Some(value) if *value > 0.0)) {
            let biggest = ends
                .iter()
                .flatten()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            assert_eq!(
                (result.retry_at, said.borrow().clone()),
                (Some(start + biggest), Vec::<String>::new()),
                "ends={ends:?} ending={ending}"
            );
        } else {
            let said = said.borrow();
            assert!(
                !said.is_empty() && said[0].contains("paid extra usage"),
                "ends={ends:?} ending={ending}: {:?}",
                *said
            );
            assert!(
                !ends.contains(&None) || result.retry_at.is_none(),
                "it would be tried again, with nothing that stops it"
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_call_that_failed_counts_as_well() {
    if !sandbox_ready() {
        return;
    }
    let cases = vec![
        (
            &*CLAUDE,
            json!({"events": [
                serde_json::from_str::<Value>(HEAD).unwrap(),
                {"type": "assistant", "text": "x".repeat(5000)}
            ]}),
            Outcome::Error,
        ),
        (
            &*CLAUDE,
            json!({"events": [serde_json::from_str::<Value>(HEAD).unwrap()], "exit": 1}),
            Outcome::Error,
        ),
        (
            &*CODEX,
            json!({"events": [{"type": "turn.failed", "error": {"message": "odd"}}], "exit": 1}),
            Outcome::Error,
        ),
        (
            &*CODEX,
            json!({"events": [{"type": "turn.failed", "error": {"message": "502"}}]}),
            Outcome::Unavailable,
        ),
    ];
    for (program, answer, outcome) in cases {
        let setup = setup();
        let limits = Limits {
            output_bytes: 4000,
            ..Default::default()
        };
        let (first, _) = setup
            .consult_with(
                program,
                &[answer.clone()],
                TurnOptions {
                    budget: Some(json!({"max_requests": 1})),
                    ..Default::default()
                },
                Some(limits),
                WrittenOptions::default(),
            )
            .await;
        assert_eq!(
            (first.outcome, first.usage.requests),
            (outcome, 1),
            "{}",
            first.detail
        );
        let (second, calls) = setup
            .consult_with(
                program,
                &[answer],
                TurnOptions {
                    budget: Some(json!({"max_requests": 1})),
                    used: Some(first.usage.clone()),
                    ..Default::default()
                },
                None,
                WrittenOptions::default(),
            )
            .await;
        assert_eq!((second.outcome, calls.len()), (Outcome::Budget, 1));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_sandbox_that_complains_hides_nothing() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let said: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let pushed = Rc::clone(&said);
    let options = WrittenOptions {
        distrust: Rc::new(move |reason| pushed.borrow_mut().push(reason.to_string())),
        ..Default::default()
    };
    let real = base::which("bwrap")
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/usr/bin/bwrap".to_string());
    replace_bwrap(
        &setup,
        &format!(
            "echo \"bwrap: a warning\"; exec {real} \"$@\""
        ),
    );
    let event = json!({"type": "item.completed", "item": {"type": "command_execution"}});
    let answer = json!({"events": [event], "exit": 1});
    let (result, _) = setup
        .consult_with(
            &CODEX,
            &[answer],
            TurnOptions::default(),
            None,
            options,
        )
        .await;
    assert_eq!(
        (result.outcome, result.usage.requests),
        (Outcome::Unavailable, 1)
    );
    assert_eq!(
        *said.borrow(),
        vec!["codex offered or used tools: command_execution".to_string()]
    );
    assert!(result.detail.contains("a warning"), "{}", result.detail);
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_call_without_any_event_counts_as_well() {
    if !sandbox_ready() {
        return;
    }
    for words in ["Failed to connect", "bwrap: odd", ""] {
        let setup = setup();
        let answer = json!({"before": words, "events": [], "exit": 1});
        let budget = json!({"max_requests": 1});
        let (first, calls) = setup
            .consult_with(
                &CODEX,
                &[answer.clone()],
                TurnOptions {
                    budget: Some(budget.clone()),
                    ..Default::default()
                },
                None,
                WrittenOptions::default(),
            )
            .await;
        assert_eq!(
            (first.outcome, first.usage.requests, calls.len()),
            (Outcome::Error, 1, 1),
            "words={words:?}"
        );
        let (second, calls) = setup
            .consult_with(
                &CODEX,
                &[answer],
                TurnOptions {
                    budget: Some(budget),
                    used: Some(first.usage.clone()),
                    ..Default::default()
                },
                None,
                WrittenOptions::default(),
            )
            .await;
        assert_eq!(
            (second.outcome, calls.len()),
            (Outcome::Budget, 1),
            "words={words:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_sandbox_that_does_not_start_costs_nothing() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    replace_bwrap(&setup, "echo \"bwrap: no permission\"; exit 1");
    let (result, calls) = setup
        .consult_with(
            &CODEX,
            &[codex(json!("x"), &[])],
            TurnOptions::default(),
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(
        (result.outcome, result.usage.requests, calls.len()),
        (Outcome::Unavailable, 0, 0)
    );
    assert!(result.detail.contains("no permission"), "{}", result.detail);
}

#[tokio::test(flavor = "current_thread")]
async fn test_the_budget_of_the_task_holds_for_every_call() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let (result, calls) = setup
        .consult_with(
            &CODEX,
            &[
                codex(json!(null), &["src/a.py"]),
                codex(json!("x"), &[]),
            ],
            TurnOptions {
                budget: Some(json!({"max_requests": 3})),
                used: Some(Usage {
                    requests: 2,
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(
        (result.outcome, result.usage.requests, calls.len()),
        (Outcome::Budget, 1, 1)
    );
    let (result, calls) = setup
        .consult_with(
            &CODEX,
            &[codex(json!("x"), &[])],
            TurnOptions {
                budget: Some(json!({"max_tokens": 1000})),
                used: Some(Usage {
                    requests: 1,
                    input_tokens: 900,
                    output_tokens: 100,
                }),
                ..Default::default()
            },
            None,
            WrittenOptions::default(),
        )
        .await;
    assert_eq!(
        (result.outcome, result.usage, calls.len()),
        (Outcome::Budget, Usage::default(), 1)
    );
}
