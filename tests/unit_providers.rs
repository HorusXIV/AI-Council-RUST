use std::rc::Rc;

use ai_council::db::Database;
use ai_council::models::{Outcome, now};
use ai_council::orchestrator::providers::{ProviderStatus, Providers};
use serde_json::Value;

fn database() -> (tempfile::TempDir, Rc<Database>) {
    let folder = tempfile::tempdir().unwrap();
    let db = Rc::new(Database::open(&folder.path().join("council.db")).unwrap());
    (folder, db)
}

#[test]
fn test_pause_and_resume_are_saved_until_down_until() {
    let (_folder, db) = database();
    let providers = Providers::new(db.clone());
    let status = providers.status("planet-express").unwrap();
    assert_eq!(
        status,
        ProviderStatus {
            name: "planet-express".to_string(),
            paused: false,
            down_until: 0.0,
            reset_known: false,
            failures: 0,
            detail: String::new(),
        }
    );
    assert!(status.available());

    providers
        .pause("planet-express", true, Some("maintenance"))
        .unwrap();
    let paused = providers.status("planet-express").unwrap();
    assert!(paused.paused);
    assert_eq!(paused.detail, "maintenance");
    assert!(!paused.available());

    providers.pause("planet-express", false, None).unwrap();
    let resumed = providers.status("planet-express").unwrap();
    assert!(!resumed.paused);
    assert_eq!(resumed.detail, "");
    assert!(resumed.available());
}

#[test]
fn test_down_until_determines_availability() {
    let (_folder, db) = database();
    let providers = Providers::new(db.clone());
    let known = providers
        .failed("claude", Outcome::Quota, "limit reached", Some(now() + 100.0))
        .unwrap();
    assert!(known.reset_known);
    assert_eq!(known.failures, 1);
    assert!(!known.available());
    let stored = providers.status("claude").unwrap();
    assert_eq!(stored.down_until, known.down_until);
    assert!(!stored.available());

    db.execute(
        "UPDATE providers SET down_until = ? WHERE name = ?",
        &[&(now() - 1.0), &"claude"],
    )
    .unwrap();
    assert!(providers.status("claude").unwrap().available());

    let status = ProviderStatus {
        name: "x".to_string(),
        paused: true,
        down_until: 0.0,
        reset_known: false,
        failures: 0,
        detail: String::new(),
    };
    assert!(!status.available());
}

#[test]
fn test_failures_count_back_off_and_are_cleared_by_success() {
    let (_folder, db) = database();
    let providers = Providers::new(db.clone());
    providers.pause("codex", true, Some("paused")).unwrap();
    let first = providers
        .failed("codex", Outcome::Unavailable, "503", None)
        .unwrap();
    assert_eq!(first.failures, 1);
    assert!(first.paused);
    assert!(!first.reset_known);
    let first_wait = first.down_until - now();
    assert!((59.0..=73.0).contains(&first_wait));
    let second = providers
        .failed("codex", Outcome::Unavailable, "503", None)
        .unwrap();
    assert_eq!(second.failures, 2);
    let second_wait = second.down_until - now();
    assert!(second_wait > first_wait * 1.5);

    let past = providers
        .failed("codex", Outcome::Quota, "late", Some(now() - 1.0))
        .unwrap();
    assert_eq!(past.failures, 3);
    assert!(!past.reset_known);
    let quota_wait = past.down_until - now();
    assert!(quota_wait > 3500.0 && quota_wait <= 4400.0);

    providers.succeeded("codex").unwrap();
    let cleared = providers.status("codex").unwrap();
    assert_eq!(cleared.failures, 0);
    assert_eq!(cleared.down_until, 0.0);
    assert!(!cleared.reset_known);
    assert_eq!(cleared.detail, "");
    assert!(cleared.paused);
    assert!(!cleared.available());
}

#[test]
fn test_events_carry_the_full_status_and_detail_is_cut_in_the_table() {
    let (_folder, db) = database();
    let providers = Providers::new(db.clone());
    let detail = "x".repeat(600);
    let status = providers
        .failed("fhnw", Outcome::Unavailable, &detail, Some(now() + 10.0))
        .unwrap();
    assert_eq!(status.detail, detail);
    let stored = providers.status("fhnw").unwrap();
    assert_eq!(stored.detail.chars().count(), 500);
    let row = db
        .one(
            "SELECT data FROM events WHERE kind = ? ORDER BY seq DESC LIMIT 1",
            &[&"provider.status"],
        )
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
    assert_eq!(data["name"], "fhnw");
    assert_eq!(data["paused"], false);
    assert_eq!(data["reset_known"], true);
    assert_eq!(data["failures"], 1);
    assert_eq!(data["detail"].as_str().unwrap().len(), 600);
    assert!(
        (data["down_until"].as_f64().unwrap() - status.down_until).abs() < 1e-6
    );
}
