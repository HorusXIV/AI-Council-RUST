mod common;

use ai_council::models::{AgentDef, Level, Mode, ReviewNeed, Role, TaskContract, parse};
use ai_council::validation::review::{
    Finding, Verdict, eligible_reviewers, parse_verdict, required_review,
};
use common::base::{self, KEY};
use serde_json::json;

fn contract(risk: Level) -> TaskContract {
    parse(json!({"objective": "part", "risk": risk.as_str()})).expect("valid contract")
}

fn mode(low: ReviewNeed, medium: ReviewNeed, high: ReviewNeed) -> Mode {
    Mode {
        low,
        medium,
        high,
        ..Mode::default()
    }
}

fn reviewer(id: &str, role: Role, provider: &str) -> AgentDef {
    base::agent_for(id, role, provider)
}

#[test]
fn test_parse_verdict_accepts_approval_and_changes() {
    let verdict = parse_verdict(r#"{"verdict": "approve"}"#).expect("approval");
    assert!(verdict.approved());
    assert_eq!(verdict.verdict, "approve");
    assert!(verdict.findings.is_empty());

    let verdict = parse_verdict(
        r#"{"verdict": "changes", "findings": [{"file": "a.py", "line": 3, "problem": "bad"}]}"#,
    )
    .expect("changes");
    assert!(!verdict.approved());
    assert_eq!(
        verdict.findings,
        vec![Finding {
            file: "a.py".to_string(),
            line: Some(3),
            problem: "bad".to_string(),
        }]
    );

    let verdict = parse_verdict(r#"{"verdict": "changes", "findings": [{"problem": "bad"}]}"#)
        .expect("defaults");
    assert!(!verdict.approved());
    assert_eq!(
        verdict.findings,
        vec![Finding {
            file: String::new(),
            line: None,
            problem: "bad".to_string(),
        }]
    );
}

#[test]
fn test_parse_verdict_reads_the_last_valid_object_in_the_text() {
    let verdict = parse_verdict(
        r#"Before {"verdict": "changes", "findings": []} after {"verdict": "approve", "findings": []} end"#,
    )
    .expect("last object");
    assert!(verdict.approved());

    let verdict = parse_verdict(r#"{"verdict": "approve"} {"verdict": "maybe"}"#)
        .expect("earlier valid object");
    assert!(verdict.approved());

    let verdict = parse_verdict(r#"{"verdict": "approve"} {"verdict":"#)
        .expect("earlier object with broken tail");
    assert!(verdict.approved());

    let verdict = parse_verdict(
        r#"{"verdict": "changes", "findings": [{"file": "a.py", "line": 3, "problem": "see {x}"}]}"#,
    )
    .expect("braces in a string");
    assert_eq!(verdict.findings[0].problem, "see {x}");
}

#[test]
fn test_an_unclear_review_is_never_an_approval() {
    for text in [
        "",
        "unreadable",
        "{}",
        r#"{"verdict": "approved"}"#,
        r#"{"verdict": "APPROVE"}"#,
        r#"{"verdict": 1}"#,
        r#"{"approve": true}"#,
        r#"{"verdict": "approve", "extra": 1}"#,
        r#"{"verdict": "approve", "findings": [{"file": "a.py"}]}"#,
        r#"{"verdict": "approve", "findings": [{"problem": ""}]}"#,
        r#"{"verdict": "approve""#,
        r#"not json {"#,
    ] {
        assert!(parse_verdict(text).is_none(), "{text:?}");
    }
}

#[test]
fn test_verdict_text_and_stored_form() {
    let empty = Verdict {
        verdict: "approve".to_string(),
        findings: Vec::new(),
    };
    assert_eq!(empty.text(), "no details given");

    let verdict = Verdict {
        verdict: "changes".to_string(),
        findings: vec![
            Finding {
                file: "a.py".to_string(),
                line: Some(3),
                problem: "bad".to_string(),
            },
            Finding {
                file: String::new(),
                line: Some(0),
                problem: "x".to_string(),
            },
            Finding {
                file: "b.py".to_string(),
                line: None,
                problem: "y".to_string(),
            },
        ],
    };
    assert_eq!(verdict.text(), "- a.py:3: bad\n- :?: x\n- b.py:?: y");

    let secret = Verdict {
        verdict: "changes".to_string(),
        findings: vec![Finding {
            file: "a.py".to_string(),
            line: Some(1),
            problem: format!("token {KEY}"),
        }],
    };
    let stored = secret.stored(1000);
    assert!(!stored.contains(KEY));
    assert!(stored.contains("[key removed]"));

    let long = Verdict {
        verdict: "changes".to_string(),
        findings: vec![Finding {
            file: "a.py".to_string(),
            line: Some(1),
            problem: "x".repeat(500),
        }],
    };
    let stored = long.stored(100);
    assert!(stored.chars().count() <= 100);
    let parsed = parse_verdict(&stored).expect("stored verdict is readable");
    assert_eq!(parsed.findings.len(), 1);
    assert_eq!(parsed.findings[0].file, "");
    assert!(parsed.findings[0].problem.chars().count() <= 25);

    let many = Verdict {
        verdict: "changes".to_string(),
        findings: (0..10)
            .map(|n| Finding {
                file: format!("{n}.py"),
                line: Some(n),
                problem: "bad".to_string(),
            })
            .collect(),
    };
    let stored = many.stored(150);
    assert!(stored.chars().count() <= 150);
    let parsed = parse_verdict(&stored).expect("stored verdict is readable");
    assert!(!parsed.approved());
    assert!(parsed.findings.len() < 10);
}

#[test]
fn test_required_review_by_risk_and_mode() {
    let automatic = mode(ReviewNeed::None, ReviewNeed::Peer, ReviewNeed::Premium);
    let quality = mode(ReviewNeed::Peer, ReviewNeed::Premium, ReviewNeed::Premium);
    let strict = Mode::default();
    for (chosen, risk, touched, expected) in [
        (&automatic, Level::Low, false, ReviewNeed::None),
        (&automatic, Level::Low, true, ReviewNeed::Peer),
        (&automatic, Level::Medium, false, ReviewNeed::Peer),
        (&automatic, Level::Medium, true, ReviewNeed::Peer),
        (&automatic, Level::High, false, ReviewNeed::Premium),
        (&automatic, Level::High, true, ReviewNeed::Premium),
        (&quality, Level::Low, false, ReviewNeed::Peer),
        (&quality, Level::Low, true, ReviewNeed::Peer),
        (&quality, Level::Medium, false, ReviewNeed::Premium),
        (&quality, Level::Medium, true, ReviewNeed::Premium),
        (&quality, Level::High, false, ReviewNeed::Premium),
        (&strict, Level::Low, false, ReviewNeed::Premium),
        (&strict, Level::Medium, true, ReviewNeed::Premium),
        (&strict, Level::High, false, ReviewNeed::Premium),
    ] {
        assert_eq!(
            required_review(&contract(risk), touched, chosen),
            expected,
            "{risk:?} touched={touched}"
        );
    }
}

#[test]
fn test_changed_tooling_files_need_a_peer_review() {
    let automatic = mode(ReviewNeed::None, ReviewNeed::Peer, ReviewNeed::Premium);
    assert_eq!(
        required_review(&contract(Level::Low), false, &automatic),
        ReviewNeed::None
    );
    assert_eq!(
        required_review(&contract(Level::Low), true, &automatic),
        ReviewNeed::Peer
    );
    assert_eq!(
        required_review(&contract(Level::Medium), true, &automatic),
        ReviewNeed::Peer
    );
}

#[test]
fn test_automatic_mode_falls_back_to_a_peer_for_changed_tooling() {
    let automatic = Mode {
        low: ReviewNeed::None,
        medium: ReviewNeed::Peer,
        high: ReviewNeed::Premium,
        alone: true,
        plan: true,
        ..Mode::default()
    };
    assert_eq!(
        required_review(&contract(Level::Low), false, &automatic),
        ReviewNeed::None
    );
    assert_eq!(
        required_review(&contract(Level::Low), true, &automatic),
        ReviewNeed::Peer
    );
}

#[test]
fn test_eligible_reviewers_are_independent_and_best_first() {
    let author = reviewer("ada", Role::JuniorDeveloper, "fhnw");
    let agents = vec![
        author.clone(),
        reviewer("zed", Role::JuniorReviewer, "fhnw"),
        reviewer("bob", Role::JuniorReviewer, "fhnw"),
        reviewer("sam", Role::SeniorReviewer, "fhnw"),
        reviewer("art", Role::Architect, "fhnw"),
        reviewer("dev", Role::SeniorEngineer, "fhnw"),
        reviewer("ext", Role::SeniorReviewer, "codex"),
    ];
    let reach = |id: &str| {
        let provider = &agents
            .iter()
            .find(|agent| agent.id == id)
            .expect("known agent")
            .provider;
        base::reach(provider)
    };
    let found = eligible_reviewers(ReviewNeed::Peer, &author, &agents, reach);
    let ids: Vec<&str> = found.iter().map(|agent| agent.id.as_str()).collect();
    assert_eq!(ids, ["sam", "bob", "zed", "art"]);

    let author = reviewer("bob", Role::JuniorReviewer, "fhnw");
    let found = eligible_reviewers(ReviewNeed::Peer, &author, &agents, reach);
    let ids: Vec<&str> = found.iter().map(|agent| agent.id.as_str()).collect();
    assert_eq!(ids, ["sam", "zed", "art"]);
}

#[test]
fn test_premium_reviewers_are_external_and_not_the_authors_model() {
    let author = reviewer("ada", Role::JuniorDeveloper, "fhnw");
    let mut local = reviewer("local", Role::SeniorReviewer, "fhnw");
    local.model = "other".to_string();
    let agents = vec![
        author.clone(),
        local,
        reviewer("codex", Role::SeniorReviewer, "codex"),
        reviewer("codex2", Role::JuniorReviewer, "codex"),
        reviewer("claude", Role::Architect, "claude"),
    ];
    let reach = |id: &str| {
        let provider = &agents
            .iter()
            .find(|agent| agent.id == id)
            .expect("known agent")
            .provider;
        base::reach(provider)
    };
    let found = eligible_reviewers(ReviewNeed::Premium, &author, &agents, reach);
    let ids: Vec<&str> = found.iter().map(|agent| agent.id.as_str()).collect();
    assert_eq!(ids, ["codex", "codex2", "claude"]);

    let author = reviewer("codex", Role::SeniorReviewer, "codex");
    let mut other_model = reviewer("claude2", Role::SeniorReviewer, "claude");
    other_model.model = "other".to_string();
    let agents = vec![
        author.clone(),
        reviewer("codex-b", Role::JuniorReviewer, "codex"),
        reviewer("claude", Role::Architect, "claude"),
        other_model,
    ];
    let reach = |id: &str| {
        let provider = &agents
            .iter()
            .find(|agent| agent.id == id)
            .expect("known agent")
            .provider;
        base::reach(provider)
    };
    let found = eligible_reviewers(ReviewNeed::Premium, &author, &agents, reach);
    let ids: Vec<&str> = found.iter().map(|agent| agent.id.as_str()).collect();
    assert_eq!(ids, ["claude2", "claude"]);
}
