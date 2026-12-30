mod common;

use std::fs;
use std::rc::Rc;

use ai_council::adapters::allowances::{self, Allowances};
use ai_council::adapters::formats::Allowance;
use ai_council::adapters::registry::{default_adapters, Office};
use ai_council::adapters::written::{Program, CLAUDE, CODEX};
use ai_council::compat;
use ai_council::config::Settings;
use ai_council::db::Database;
use ai_council::models::{now, parse, Outcome, Role, TurnResult};
use ai_council::orchestrator::providers::Providers;
use ai_council::security::broker::{Gate, OnAnswer};
use ai_council::security::supplies::Supplies;
use common::base;
use common::fake_programs::{
    claude, codex, setup, Setup, TurnOptions, SUBSCRIPTION,
};
use serde_json::{json, Map, Value};

fn skip(reason: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
}

fn sandbox_ready() -> bool {
    if base::sandbox_available() {
        return true;
    }
    let missing = base::missing_tools();
    if !missing.is_empty() {
        skip(&format!("not installed: {}", missing.join(", ")));
    } else {
        skip("a user session (XDG_RUNTIME_DIR)");
    }
    false
}

fn merge(base: &Value, more: Value) -> Value {
    let mut merged = base.clone();
    if let (Value::Object(target), Value::Object(extra)) = (&mut merged, more) {
        for (key, value) in extra {
            target.insert(key, value);
        }
    }
    merged
}

fn with(base: &Value, entries: &[(&str, Value)]) -> Value {
    let mut extra = Map::new();
    for (key, value) in entries {
        extra.insert((*key).to_string(), value.clone());
    }
    merge(base, Value::Object(extra))
}

fn windows(used: f64, more: &[(&str, Value)]) -> Value {
    let primary = json!({
        "usedPercent": used,
        "windowDurationMins": 300,
        "resetsAt": compat::round_half_even(now()) + 600,
    });
    let base = json!({"ordinaryUsageAllowed": true, "rateLimits": {"primary": primary}});
    json!({"result": with(&base, more)})
}

fn report() -> Value {
    let window = json!({
        "usedPercent": 1,
        "windowDurationMins": 300,
        "resetsAt": 4_000_000_000i64,
    });
    json!({"ordinaryUsageAllowed": true, "rateLimits": {"primary": window, "secondary": null}})
}

struct TestOffice {
    settings: Rc<Settings>,
    db: Rc<Database>,
    supplies: Rc<Supplies>,
    providers: Rc<Providers>,
    timeout: f64,
}

impl Office for TestOffice {
    fn settings(&self) -> Rc<Settings> {
        Rc::clone(&self.settings)
    }

    fn db(&self) -> Rc<Database> {
        Rc::clone(&self.db)
    }

    fn supplies(&self) -> Rc<Supplies> {
        Rc::clone(&self.supplies)
    }

    fn providers(&self) -> Rc<Providers> {
        Rc::clone(&self.providers)
    }

    fn inference_gate(&self, _provider: &str) -> Gate {
        Rc::new(|_| None)
    }

    fn record_answer(&self, _provider: &str) -> OnAnswer {
        Rc::new(|_, _| {})
    }

    fn allowance_timeout(&self) -> f64 {
        self.timeout
    }
}

async fn ask(
    setup: &Setup,
    program: &Program,
    server: Value,
    answers: Vec<Value>,
    before: Vec<Allowance>,
    timeout: f64,
) -> (TurnResult, usize, Vec<Allowance>) {
    let name = program.name.clone();
    let folder = setup.logins.join(&name);
    let server = json!({"account/rateLimits/read": server});
    fs::write(
        folder.join("server.json"),
        serde_json::to_string(&server).expect("encode server"),
    )
    .expect("write server");
    fs::write(
        folder.join("answers.json"),
        serde_json::to_string(&Value::Array(answers)).expect("encode answers"),
    )
    .expect("write answers");

    let reviewer = base::agent_for("kurt", Role::SeniorReviewer, &name);
    let mut providers = Map::new();
    providers.insert(name.clone(), json!({"kind": name, "reach": "external"}));
    let mut agents = Map::new();
    agents.insert(
        "kurt".to_string(),
        serde_json::to_value(&reviewer).expect("encode agent"),
    );
    let settings: Settings = parse(json!({
        "root": setup.root.path().to_string_lossy(),
        "providers": providers,
        "agents": agents,
        "slice": base::slice(),
    }))
    .expect("valid settings");
    let settings = Rc::new(settings);
    fs::create_dir_all(settings.state()).expect("create state folder");
    let db = Rc::new(Database::open(&settings.database()).expect("open database"));
    Allowances::new(Rc::clone(&db))
        .save(&name, &before, false)
        .expect("save allowances before");
    let office = TestOffice {
        settings: Rc::clone(&settings),
        db: Rc::clone(&db),
        supplies: Rc::new(Supplies::new(&settings, None, None)),
        providers: Rc::new(Providers::new(Rc::clone(&db))),
        timeout,
    };
    let adapters = default_adapters(&office);
    let adapter = adapters.get(&name).expect("provider adapter");
    let turn = setup.turn_for(program, TurnOptions::default());
    let result = adapter.run(turn).await;

    let calls_path = folder.join("calls.jsonl");
    let calls = if calls_path.exists() {
        fs::read_to_string(&calls_path)
            .expect("read calls")
            .lines()
            .count()
    } else {
        0
    };
    let known = Allowances::new(Rc::clone(&db))
        .known(&name)
        .expect("known allowances");
    (result, calls, known)
}

#[tokio::test(flavor = "current_thread")]
async fn test_codex_is_asked_what_is_left_before_each_call() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let (result, calls, known) = ask(
        &setup,
        &CODEX,
        windows(40.0, &[]),
        vec![codex(json!("yes"), &[])],
        vec![],
        30.0,
    )
    .await;
    assert_eq!(
        (result.outcome, result.text.as_str(), calls),
        (Outcome::Ok, "yes", 1),
        "{}",
        result.detail
    );
    let found: Vec<(&str, f64)> = known
        .iter()
        .map(|allowance| (allowance.name.as_str(), allowance.used))
        .collect();
    assert_eq!(found, vec![("5 hours", 0.4)]);
}

#[tokio::test(flavor = "current_thread")]
async fn test_codex_is_not_called_without_included_usage() {
    if !sandbox_ready() {
        return;
    }
    let cases = vec![
        (
            windows(97.0, &[]),
            Outcome::Quota,
            "97% of the allowance for 5 hours is used",
        ),
        (
            windows(40.0, &[("ordinaryUsageAllowed", json!(false))]),
            Outcome::Quota,
            "the usage of the plan is used up",
        ),
        (
            json!({"error": {"message": "not logged in"}}),
            Outcome::Unavailable,
            "not logged in",
        ),
    ];
    for (server, outcome, detail) in cases {
        let setup = setup();
        let (result, calls, _) = ask(
            &setup,
            &CODEX,
            server,
            vec![codex(json!("paid extra"), &[])],
            vec![],
            30.0,
        )
        .await;
        assert_eq!((result.outcome, calls), (outcome, 0), "{}", result.detail);
        assert!(result.detail.contains(detail), "{}", result.detail);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_an_unclear_answer_about_the_allowance_changes_nothing() {
    if !sandbox_ready() {
        return;
    }
    let window = || {
        json!({
            "usedPercent": 1,
            "windowDurationMins": 300,
            "resetsAt": 4_000_000_000i64,
        })
    };
    let clear = report();
    let cases = vec![
        json!({}),
        json!({"rateLimits": clear["rateLimits"].clone()}),
        json!({"ordinaryUsageAllowed": true}),
        with(&clear, &[("ordinaryUsageAllowed", json!("false"))]),
        with(&clear, &[("ordinaryUsageAllowed", Value::Null)]),
        with(&clear, &[("rateLimits", Value::Null)]),
        with(
            &clear,
            &[("rateLimits", json!({"primary": null, "secondary": null}))],
        ),
        with(
            &clear,
            &[(
                "rateLimits",
                json!({"primary": with(&window(), &[("usedPercent", json!("few"))])}),
            )],
        ),
        with(
            &clear,
            &[(
                "rateLimits",
                json!({"primary": with(&window(), &[("usedPercent", json!(-1))])}),
            )],
        ),
        with(
            &clear,
            &[(
                "rateLimits",
                json!({"primary": with(&window(), &[("windowDurationMins", Value::Null)])}),
            )],
        ),
        with(
            &clear,
            &[("rateLimits", json!({"primary": window(), "secondary": {}}))],
        ),
        with(
            &clear,
            &[(
                "rateLimits",
                json!({
                    "primary": with(&window(), &[("usedPercent", json!(95))]),
                    "secondary": window(),
                }),
            )],
        ),
    ];
    for answer in cases {
        let setup = setup();
        let before = vec![Allowance {
            name: "5 hours".to_string(),
            used: 0.5,
            resets_at: Some(compat::round_half_even(now()) as f64 + 600.0),
        }];
        let (result, calls, known) = ask(
            &setup,
            &CODEX,
            json!({"result": answer}),
            vec![codex(json!("paid extra"), &[])],
            before.clone(),
            30.0,
        )
        .await;
        assert_eq!(
            (result.outcome, calls),
            (Outcome::Unavailable, 0),
            "{}",
            result.detail
        );
        assert_eq!(known, before, "{}", result.detail);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_the_report_that_the_unclear_ones_are_made_of_is_clear() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let (result, calls, _) = ask(
        &setup,
        &CODEX,
        json!({"result": report()}),
        vec![codex(json!("yes"), &[])],
        vec![],
        30.0,
    )
    .await;
    assert_eq!((result.outcome, calls), (Outcome::Ok, 1), "{}", result.detail);
}

#[tokio::test(flavor = "current_thread")]
async fn test_claude_is_called_with_a_subscription() {
    if !sandbox_ready() {
        return;
    }
    let setup = setup();
    let (result, calls, _) = ask(
        &setup,
        &CLAUDE,
        Value::Null,
        vec![claude(json!("yes"), &[], &[])],
        vec![],
        30.0,
    )
    .await;
    assert_eq!((result.outcome, calls), (Outcome::Ok, 1), "{}", result.detail);
}

#[tokio::test(flavor = "current_thread")]
async fn test_claude_is_not_called_without_a_subscription() {
    if !sandbox_ready() {
        return;
    }
    let statuses = vec![
        json!({"authMethod": "api_key"}),
        json!({"apiProvider": "bedrock"}),
        json!({"loggedIn": false, "authMethod": "none"}),
        json!({"loggedIn": false}),
        json!({"loggedIn": Value::Null}),
        json!({"loggedIn": "yes"}),
        json!({"loggedIn": 1}),
        json!({"loggedIn": 1.0}),
    ];
    for status in statuses {
        let setup = setup();
        let status = merge(&*SUBSCRIPTION, status);
        fs::write(
            setup.logins.join("claude").join("status.json"),
            serde_json::to_string(&status).expect("encode status"),
        )
        .expect("write claude status");
        let (result, calls, _) = ask(
            &setup,
            &CLAUDE,
            Value::Null,
            vec![claude(json!("yes"), &[], &[])],
            vec![],
            30.0,
        )
        .await;
        assert_eq!(
            (result.outcome, calls),
            (Outcome::Unavailable, 0),
            "{}",
            result.detail
        );
        assert!(
            result.detail.contains("ai-council login claude"),
            "{}",
            result.detail
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_claude_is_not_called_if_the_question_about_its_login_fails() {
    if !sandbox_ready() {
        return;
    }
    let problems = vec![
        json!({"exit": 1}),
        json!({"sleep": 30}),
        json!({"more": 2_097_152i64}),
    ];
    for problem in problems {
        let setup = setup();
        let status = merge(&*SUBSCRIPTION, problem);
        fs::write(
            setup.logins.join("claude").join("status.json"),
            serde_json::to_string(&status).expect("encode status"),
        )
        .expect("write claude status");
        let (result, calls, _) = ask(
            &setup,
            &CLAUDE,
            Value::Null,
            vec![claude(json!("yes"), &[], &[])],
            vec![],
            2.0,
        )
        .await;
        assert_eq!(
            (result.outcome, calls),
            (Outcome::Unavailable, 0),
            "{}",
            result.detail
        );
        assert!(
            result.detail.contains("did not say how"),
            "{}",
            result.detail
        );
    }
}

#[test]
fn test_old_allowances_do_not_count() {
    let (_folder, db) = base::db();
    let started = now();
    let kept = Allowances::new(Rc::clone(&db));
    kept.save(
        "codex",
        &[
            Allowance {
                name: "a".to_string(),
                used: 1.0,
                resets_at: Some(started + 100.0),
            },
            Allowance {
                name: "b".to_string(),
                used: 1.0,
                resets_at: None,
            },
        ],
        false,
    )
    .expect("save allowances");
    let names = |found: Vec<Allowance>| -> Vec<String> {
        found.into_iter().map(|allowance| allowance.name).collect()
    };
    assert_eq!(names(kept.known("codex").expect("known")), vec!["a", "b"]);
    let kept = kept.with_clock(move || started + 200.0);
    assert_eq!(names(kept.known("codex").expect("known")), vec!["b"]);
    let kept = kept.with_clock(move || started + allowances::FRESH + 200.0);
    assert!(kept.known("codex").expect("known").is_empty());
    assert!(kept.known("claude").expect("known").is_empty());
}

#[test]
fn test_a_complete_report_replaces_the_one_before() {
    let (_folder, db) = base::db();
    let kept = Allowances::new(Rc::clone(&db));
    kept.save(
        "codex",
        &[
            Allowance {
                name: "5 hours".to_string(),
                used: 0.99,
                resets_at: None,
            },
            Allowance {
                name: "7 days".to_string(),
                used: 0.1,
                resets_at: None,
            },
        ],
        false,
    )
    .expect("save codex");
    kept.save(
        "claude",
        &[Allowance {
            name: "5 hours".to_string(),
            used: 0.5,
            resets_at: None,
        }],
        false,
    )
    .expect("save claude");
    kept.save(
        "codex",
        &[Allowance {
            name: "30 days".to_string(),
            used: 0.2,
            resets_at: None,
        }],
        true,
    )
    .expect("replace codex");
    let names = |provider: &str| -> Vec<String> {
        kept.known(provider)
            .expect("known")
            .into_iter()
            .map(|allowance| allowance.name)
            .collect()
    };
    assert_eq!(names("codex"), vec!["30 days"]);
    assert_eq!(names("claude"), vec!["5 hours"]);
    kept.save(
        "claude",
        &[Allowance {
            name: "7 days".to_string(),
            used: 0.3,
            resets_at: None,
        }],
        false,
    )
    .expect("add claude");
    assert_eq!(names("claude"), vec!["5 hours", "7 days"]);
}
