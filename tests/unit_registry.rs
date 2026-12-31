use ai_council::adapters::registry::check_kinds;
use ai_council::config::Settings;
use ai_council::models::parse;
use serde_json::{json, Value};

fn settings(providers: Value) -> Settings {
    parse(json!({"root": "/tmp/example", "providers": providers, "agents": {}}))
        .expect("settings")
}

#[test]
fn enabled_kinds_without_adapter_report_an_error() {
    for (kind, reach) in [("grok", "external"), ("openai_api", "fhnw")] {
        let settings = settings(json!({
            "p": {"kind": kind, "reach": reach, "enabled": true}
        }));
        let error = check_kinds(&settings).expect_err("missing adapter");
        assert_eq!(
            error.to_string(),
            format!(
                "provider p: there is no adapter for kind '{kind}' yet; set enabled = false"
            )
        );
    }
}

#[test]
fn disabled_provider_without_adapter_is_fine() {
    let settings = settings(json!({
        "p": {"kind": "grok", "reach": "external", "enabled": false},
        "q": {"kind": "openai_api", "reach": "fhnw", "enabled": false}
    }));
    assert!(check_kinds(&settings).is_ok());
}

#[test]
fn kinds_with_adapters_and_mock_are_fine() {
    let settings = settings(json!({
        "opencode": {"kind": "opencode", "reach": "machine"},
        "claude": {"kind": "claude", "reach": "external"},
        "codex": {"kind": "codex", "reach": "external"},
        "antigravity": {"kind": "antigravity", "reach": "external"},
        "mock": {"kind": "mock", "reach": "machine"}
    }));
    assert!(check_kinds(&settings).is_ok());
}

#[test]
fn first_provider_without_adapter_is_named() {
    let settings = settings(json!({
        "z": {"kind": "grok", "reach": "external"},
        "a": {"kind": "openai_api", "reach": "fhnw"}
    }));
    let error = check_kinds(&settings).expect_err("missing adapter");
    assert_eq!(
        error.to_string(),
        "provider z: there is no adapter for kind 'grok' yet; set enabled = false"
    );
}
