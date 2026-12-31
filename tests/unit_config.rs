mod common;

use common::base;

use ai_council::config::{
    BALANCED, Computer, Concurrency, ConfigError, GitHub, ProviderConfig, Settings, Staff, Timing,
    Web, load, project_root,
};
use ai_council::models::{DataPolicy, Job, Mode, Role, parse};
use ai_council::security::packages::Registries;
use ai_council::security::policy::{
    PolicyViolation, Reach, Verdict, decide, inherit, judge, require, strictest,
};
use ai_council::security::sandbox::Limits;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn keys(map: &serde_json::Map<String, Value>) -> Vec<String> {
    map.keys().cloned().collect()
}

fn root() -> TempDir {
    let root = tempfile::tempdir().expect("create temporary root");
    fs::create_dir_all(root.path().join("config")).expect("create config");
    fs::create_dir_all(root.path().join("agents")).expect("create agents");
    fs::write(
        root.path().join("config/default.toml"),
        "[concurrency]\nbuilds = 2\nrequests = 3\n[providers.p]\nkind = \"mock\"\nreach = \"fhnw\"\nmodels = [\"m\"]\n",
    )
    .expect("write default.toml");
    root
}

fn write_agent(root: &Path, values: &[(&str, &str)]) {
    let mut fields: Vec<(String, String)> = vec![
        ("role".to_string(), "junior_developer".to_string()),
        ("provider".to_string(), "p".to_string()),
        ("model".to_string(), "m".to_string()),
        ("responsibilities".to_string(), "x".to_string()),
    ];
    for (key, value) in values {
        if let Some(slot) = fields.iter_mut().find(|(name, _)| name == key) {
            slot.1 = (*value).to_string();
        } else {
            fields.push(((*key).to_string(), (*value).to_string()));
        }
    }
    let text: String = fields
        .iter()
        .map(|(key, value)| {
            format!(
                "{key} = {}\n",
                serde_json::to_string(value).expect("quote value")
            )
        })
        .collect();
    fs::write(root.join("agents/ada.toml"), text).expect("write agent");
}

#[test]
fn agents_of_an_unlimited_provider_have_copies() {
    let agents = base::agents();
    let staff = Staff::new(agents.clone(), ["fhnw"]);
    let copy = staff.get("ben-3").expect("copy of ben");
    let original = agents.get("ben").expect("ben");
    assert_eq!((copy.id.as_str(), copy.role, copy.can_write), ("ben-3", original.role, true));
    assert!(copy.elastic);
    assert!(staff.contains("ben-3"));
    assert_eq!(
        staff.iter().cloned().collect::<Vec<_>>(),
        agents.keys().cloned().collect::<Vec<_>>()
    );
    assert_eq!(
        staff
            .copy_of(original, ["ben", "ben-2"])
            .expect("free copy")
            .id,
        "ben-3"
    );
    for wrong in [
        "ben-1",
        "ben-02",
        "ben-",
        "ben-x",
        "zoe-2",
        "claude-2",
        "ben-2-2",
    ] {
        assert!(!staff.contains(wrong), "{wrong}");
        assert!(staff.get(wrong).is_none(), "{wrong}");
    }
    assert!(
        staff
            .copy_of(agents.get("claude").expect("claude"), std::iter::empty::<&str>())
            .is_none()
    );
    let originals: Vec<Option<&str>> = ["ben-3", "ben", "gone", ""]
        .iter()
        .map(|id| staff.original(id).map(|agent| agent.id.as_str()))
        .collect();
    assert_eq!(originals, [Some("ben"), Some("ben"), None, None]);
    assert_eq!(staff.len(), agents.len());
    assert!(!staff.is_empty());
}

#[test]
fn local_file_overrides_single_values() {
    let root = root();
    write_agent(root.path(), &[]);
    fs::write(
        root.path().join("config/local.toml"),
        "[concurrency]\nbuilds = 1\n",
    )
    .expect("write local.toml");
    let settings = load(Some(root.path())).expect("load");
    let concurrency = &settings.concurrency;
    assert_eq!((concurrency.builds, concurrency.requests), (1, 3));
    assert_eq!(settings.root, root.path());
}

#[test]
fn mistakes_are_reported() {
    for (key, value) in [
        ("provider", "x"),
        ("model", "x"),
        ("role", "boss"),
        ("colour", "red"),
    ] {
        let root = root();
        write_agent(root.path(), &[(key, value)]);
        let error = load(Some(root.path())).err().expect("wrong configuration");
        let text = error.to_string();
        match key {
            "provider" => assert_eq!(text, format!("agent ada: unknown provider {value}")),
            "model" => assert_eq!(
                text,
                format!("agent ada: model {value} is not listed for p")
            ),
            _ => assert!(text.contains("configuration in"), "{text}"),
        }
        assert!(!text.is_empty());
    }
}

#[test]
fn a_subscription_is_never_called_local() {
    for kind in ["claude", "codex", "antigravity", "grok"] {
        for reach in ["machine", "fhnw"] {
            let root = root();
            write_agent(root.path(), &[]);
            fs::write(
                root.path().join("config/local.toml"),
                format!("[providers.x]\nkind = \"{kind}\"\nreach = \"{reach}\"\n"),
            )
            .expect("write local.toml");
            let error = load(Some(root.path()))
                .err()
                .expect("subscription at a local reach");
            let text = error.to_string();
            assert!(
                text.contains(&format!(
                    "{kind} sends everything to its provider, so its reach has to be external"
                )),
                "{text}"
            );
            assert!(text.contains("has to be external"), "{text}");
        }
    }
}

#[test]
fn more_risk_is_never_reviewed_less() {
    for mode in [
        json!({"high": "peer"}),
        json!({"low": "premium", "medium": "peer"}),
    ] {
        let error = parse::<Mode>(mode).expect_err("review too weak");
        assert!(error.reason.contains("risk"), "{}", error.reason);
    }
}

fn shipped_root() -> tempfile::TempDir {
    let shipped = project_root();
    let isolated = tempfile::tempdir().expect("create isolated root");
    fs::create_dir_all(isolated.path().join("config")).expect("create config");
    fs::create_dir_all(isolated.path().join("agents")).expect("create agents");
    fs::copy(
        shipped.join("config/default.toml"),
        isolated.path().join("config/default.toml"),
    )
    .expect("copy default.toml");
    for entry in fs::read_dir(shipped.join("agents")).expect("read agents") {
        let source = entry.expect("agent entry").path();
        if source
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".toml"))
        {
            fs::copy(
                &source,
                isolated
                    .path()
                    .join("agents")
                    .join(source.file_name().expect("agent file name")),
            )
            .expect("copy agent");
        }
    }
    isolated
}

#[test]
fn the_default_mode_is_the_one_that_is_shipped() {
    let text = fs::read_to_string(project_root().join("config/default.toml"))
        .expect("read default.toml");
    let shipped: Value = toml::from_str(&text).expect("parse default.toml");
    assert_eq!(
        keys(shipped["modes"].as_object().expect("modes")),
        ["automatic", "economy", "balanced", "quality"]
    );
    assert_eq!(shipped["mode"], json!("automatic"));
    let balanced: Mode = parse(shipped["modes"]["balanced"].clone()).expect("balanced mode");
    assert_eq!(balanced, BALANCED);
    let automatic: Mode =
        parse(shipped["modes"]["automatic"].clone()).expect("automatic mode");
    assert_eq!(automatic.extensions, 2);
}

#[test]
fn loads_the_bundled_configuration_with_all_agents() {
    let isolated = shipped_root();
    let root = isolated.path().to_path_buf();
    let settings = load(Some(&root)).expect("load shipped configuration");
    let agents = settings.agents.keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        agents,
        [
            "ada", "ben", "deepseek", "emil", "grace", "grok", "hugo", "iris", "kurt",
            "linus", "nora", "otto", "rosa", "vera"
        ]
    );
    for name in ["hugo", "grok", "deepseek", "iris"] {
        assert!(settings.agents.contains_key(name), "{name}");
    }
    for agent in settings.agents.values() {
        assert!(
            settings.providers.contains_key(&agent.provider),
            "{}: unknown provider {}",
            agent.id,
            agent.provider
        );
    }

    let hugo = settings.agents.get("hugo").expect("hugo");
    assert_eq!(hugo.role, Role::SeniorEngineer);
    assert_eq!(hugo.provider, "antigravity-3p");
    assert_eq!(hugo.model, "claude-sonnet-5-5-high");
    assert!(!hugo.can_write);
    assert_eq!(
        hugo.responsibilities,
        "Help juniors that are stuck with a clear next step, and plan if the chief architect cannot."
    );
    assert_eq!(hugo.turn_timeout, 900);

    let grok = settings.agents.get("grok").expect("grok");
    assert_eq!(grok.role, Role::SeniorReviewer);
    assert_eq!(grok.provider, "grok");
    assert_eq!(grok.model, "default");
    assert!(!grok.can_write);
    assert_eq!(
        grok.responsibilities,
        "Review risky changes for correctness, security and data loss. Report only what goes wrong and when."
    );
    assert_eq!(grok.turn_timeout, 900);

    let deepseek = settings.agents.get("deepseek").expect("deepseek");
    assert_eq!(deepseek.role, Role::SeniorEngineer);
    assert_eq!(deepseek.provider, "deepseek");
    assert_eq!(deepseek.model, "deepseek-reasoner");
    assert!(!deepseek.can_write);
    assert_eq!(
        deepseek.responsibilities,
        "Help juniors that are stuck with a clear next step, and review complex changes in writing."
    );
    assert_eq!(deepseek.turn_timeout, 900);

    let iris = settings.agents.get("iris").expect("iris");
    assert_eq!(iris.role, Role::JuniorReviewer);
    assert_eq!(iris.provider, "planet-express");
    assert_eq!(iris.model, "dsv41-flash");
    assert!(!iris.can_write);
    assert_eq!(iris.tools, ["read"]);
    assert_eq!(
        iris.responsibilities,
        "Review changes against their contract. Report only problems you can point to in the code."
    );
    assert_eq!(iris.turn_timeout, 1800);

    assert_eq!(settings.build_sandbox, None);
    assert_eq!(settings.build_limits(), settings.sandbox);
    assert_eq!(settings.timing.review_batch_window, 45.0);
    assert_eq!(settings.timing.review_batch_size, 4);
    assert!(!settings.computer.keep_awake_lid);
    for name in ["claude", "codex", "antigravity", "antigravity-3p", "grok"] {
        assert_eq!(
            settings.providers.get(name).expect(name).max_usage,
            Some(0.90),
            "{name}"
        );
    }
    assert_eq!(
        settings.providers.get("deepseek").expect("deepseek").max_usage,
        None
    );
}

#[test]
fn shipped_configuration_and_agents_load() {
    let isolated = shipped_root();
    let root = isolated.path().to_path_buf();
    let settings = load(Some(&root)).expect("load shipped configuration");
    assert_eq!(settings.root, root);
    assert_eq!(settings.mode, "automatic");
    assert!(settings.fhnw_allowed);
    assert_eq!(settings.slice, "aicouncil.slice");
    assert_eq!(
        settings.providers.keys().cloned().collect::<Vec<_>>(),
        [
            "planet-express",
            "claude",
            "codex",
            "antigravity",
            "antigravity-3p",
            "grok",
            "deepseek"
        ]
    );
    assert_eq!(
        settings.modes.keys().cloned().collect::<Vec<_>>(),
        ["automatic", "economy", "balanced", "quality"]
    );
    assert_eq!(
        settings.agents.keys().cloned().collect::<Vec<_>>(),
        [
            "ada", "ben", "deepseek", "emil", "grace", "grok", "hugo", "iris", "kurt",
            "linus", "nora", "otto", "rosa", "vera"
        ]
    );
    assert_eq!(settings.concurrency, Concurrency::default());
    assert_eq!(settings.timing, Timing::default());
    assert_eq!(settings.sandbox, Limits::default());
    assert_eq!(settings.build_sandbox, None);
    assert_eq!(settings.build_limits(), settings.sandbox);
    assert_eq!(
        settings.computer,
        Computer {
            keep_awake: true,
            keep_awake_lid: false,
            keep_days: 14.0
        }
    );
    assert_eq!(settings.web, Web { port: 8765 });
    assert_eq!(settings.github, GitHub::default());
    assert_eq!(
        settings.packages,
        Registries {
            enabled: true,
            hosts: [
                "index.crates.io",
                "static.crates.io",
                "pypi.org",
                "files.pythonhosted.org",
                "hackage.haskell.org",
                "repo.maven.apache.org",
                "plugins.gradle.org",
                "plugins-artifacts.gradle.org",
                "registry.npmjs.org",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        }
    );

    let planet = settings
        .providers
        .get("planet-express")
        .expect("planet express");
    assert_eq!(planet.kind, "opencode");
    assert_eq!(planet.reach, Reach::Fhnw);
    assert!(planet.enabled);
    assert_eq!(
        planet.base_url.as_deref(),
        Some("https://www.cs.technik.fhnw.ch/planet-express/v1")
    );
    assert_eq!(
        planet.api_key_file.as_deref(),
        Some("~/.config/opencode/secrets/planet-express.key")
    );
    assert_eq!(planet.models, ["dsv41-flash"]);
    assert_eq!(planet.ocr.as_deref(), Some("glm-ocr"));
    assert_eq!(planet.max_turns, None);
    assert_eq!(planet.max_per_day, None);
    assert_eq!(planet.max_usage, None);
    assert_eq!(planet.allowance_prefix, None);
    for (name, kind, expected_prefix) in [
        ("claude", "claude", None),
        ("codex", "codex", None),
        ("antigravity", "antigravity", Some("gemini")),
        ("antigravity-3p", "antigravity", Some("3p")),
        ("grok", "grok", None),
    ] {
        let provider = settings.providers.get(name).expect(name);
        assert_eq!(provider.kind, kind);
        assert_eq!(provider.reach, Reach::External);
        assert!(!provider.enabled);
        assert_eq!(provider.max_turns, Some(1));
        assert_eq!(provider.max_per_day, None);
        assert_eq!(provider.max_usage, Some(0.90));
        assert_eq!(provider.allowance_prefix.as_deref(), expected_prefix);
    }
    let deepseek = settings.providers.get("deepseek").expect("deepseek");
    assert_eq!(deepseek.kind, "openai_api");
    assert_eq!(deepseek.reach, Reach::External);
    assert!(!deepseek.enabled);
    assert_eq!(
        deepseek.base_url.as_deref(),
        Some("https://api.deepseek.com/v1")
    );
    assert_eq!(
        deepseek.api_key_file.as_deref(),
        Some("~/.config/opencode/secrets/deepseek.key")
    );
    assert_eq!(deepseek.models, ["deepseek-reasoner", "deepseek-chat"]);
    assert_eq!(deepseek.max_turns, Some(1));
    assert_eq!(deepseek.max_per_day, Some(25));
    assert_eq!(deepseek.max_usage, None);
    assert_eq!(deepseek.allowance_prefix, None);

    let balanced = settings.modes.get("balanced").expect("balanced");
    assert_eq!(*balanced, BALANCED);
    let automatic = settings.modes.get("automatic").expect("automatic");
    assert_eq!(automatic.low, ai_council::models::ReviewNeed::None);
    assert_eq!(automatic.medium, ai_council::models::ReviewNeed::Peer);
    assert_eq!(automatic.rescues, 2);
    assert_eq!(automatic.restarts, 2);
    assert_eq!(automatic.extensions, 2);
    assert_eq!(automatic.rounds, Some(1));
    assert!(automatic.alone);
    assert!(automatic.plan);
    assert!(!automatic.accept);

    let ada = settings.agents.get("ada").expect("ada");
    assert_eq!(ada.role, Role::JuniorDeveloper);
    assert_eq!(ada.provider, "planet-express");
    assert_eq!(ada.model, "dsv41-flash");
    assert!(ada.can_write);
    assert_eq!(ada.tools, ["read", "edit", "shell"]);
    let emil = settings.agents.get("emil").expect("emil");
    assert_eq!(emil.turn_timeout, 900);
    assert_eq!(emil.effort, None);
    let kurt = settings.agents.get("kurt").expect("kurt");
    assert_eq!(kurt.effort.as_deref(), Some("high"));
    assert_eq!(kurt.turn_timeout, 900);

    assert_eq!(settings.state(), root.join("state"));
    assert_eq!(settings.database(), root.join("state/council.db"));
    assert_eq!(settings.run_dir(), root.join("state/run"));
    assert_eq!(settings.downloads(), root.join("state/packages"));
    assert_eq!(settings.homes(), root.join("state/homes"));
    assert_eq!(settings.login("claude"), root.join("state/logins/claude"));
    assert_eq!(settings.worktrees(), root.join(".worktrees"));
    assert_eq!(settings.artifacts(), root.join("artifacts"));
    assert_eq!(settings.skills(), root.join("skills"));
    assert_eq!(
        settings.documents("job-1"),
        root.join("artifacts/job-1/documents")
    );

    let copy = settings.staff().get("ben-2").expect("copy of ben");
    assert_eq!(copy.id, "ben-2");
    assert!(copy.elastic);
    assert!(copy.can_write);
    assert_eq!(settings.reach("ada"), Reach::Fhnw);
    assert_eq!(settings.reach("ben-2"), Reach::Fhnw);
    assert_eq!(settings.reach("kurt"), Reach::External);
    assert_eq!(settings.reach("vera"), Reach::External);
}

#[test]
fn settings_defaults_and_order() {
    let settings: Settings =
        parse(json!({"root": "/tmp/example", "providers": {}, "agents": {}})).expect("settings");
    assert_eq!(settings.concurrency, Concurrency::default());
    assert_eq!(settings.timing, Timing::default());
    assert_eq!(settings.sandbox, Limits::default());
    assert_eq!(settings.build_sandbox, None);
    assert_eq!(settings.build_limits(), Limits::default());
    assert_eq!(settings.computer, Computer::default());
    assert_eq!(settings.web, Web::default());
    assert_eq!(settings.github, GitHub::default());
    assert_eq!(settings.packages, Registries::default());
    assert_eq!(settings.mode, "balanced");
    assert_eq!(
        settings.modes.keys().cloned().collect::<Vec<_>>(),
        ["balanced"]
    );
    assert_eq!(settings.modes.get("balanced"), Some(&BALANCED));
    assert!(!settings.fhnw_allowed);
    assert_eq!(settings.slice, "aicouncil.slice");
    let root = Path::new("/tmp/example");
    assert_eq!(settings.state(), root.join("state"));
    assert_eq!(settings.database(), root.join("state/council.db"));
    assert_eq!(settings.run_dir(), root.join("state/run"));
    assert_eq!(settings.downloads(), root.join("state/packages"));
    assert_eq!(settings.homes(), root.join("state/homes"));
    assert_eq!(settings.login("codex"), root.join("state/logins/codex"));
    assert_eq!(settings.worktrees(), root.join(".worktrees"));
    assert_eq!(settings.artifacts(), root.join("artifacts"));
    assert_eq!(settings.skills(), root.join("skills"));
    assert_eq!(
        settings.documents("j"),
        root.join("artifacts/j/documents")
    );

    let agent = |id: &str, role: &str| {
        json!({
            "id": id,
            "role": role,
            "provider": "z",
            "model": "m",
            "responsibilities": "x"
        })
    };
    let ordered: Settings = parse(json!({
        "root": "/r",
        "mode": "b",
        "modes": {"first": {}, "b": {}},
        "providers": {
            "z": {"kind": "mock", "reach": "machine"},
            "a": {"kind": "mock", "reach": "machine"}
        },
        "agents": {
            "zoe": agent("zoe", "junior_tester"),
            "ada": agent("ada", "junior_developer")
        }
    }))
    .expect("ordered settings");
    assert_eq!(
        ordered.modes.keys().cloned().collect::<Vec<_>>(),
        ["first", "b"]
    );
    assert_eq!(
        ordered.providers.keys().cloned().collect::<Vec<_>>(),
        ["z", "a"]
    );
    assert_eq!(
        ordered.agents.keys().cloned().collect::<Vec<_>>(),
        ["zoe", "ada"]
    );
    assert_eq!(
        ordered.staff().iter().cloned().collect::<Vec<_>>(),
        ["zoe", "ada"]
    );
    let value = serde_json::to_value(&settings).expect("serialize settings");
    assert_eq!(
        keys(value.as_object().expect("settings object")),
        [
            "root",
            "concurrency",
            "timing",
            "sandbox",
            "build_sandbox",
            "computer",
            "web",
            "github",
            "packages",
            "mode",
            "modes",
            "fhnw_allowed",
            "slice",
            "providers",
            "agents",
        ]
    );

    let error = parse::<Settings>(json!({
        "root": "/r",
        "mode": "x",
        "providers": {},
        "agents": {}
    }))
    .expect_err("unknown mode");
    assert_eq!(error.path, ".");
    assert_eq!(error.reason, "mode 'x' is not one of balanced");
    let error = parse::<Settings>(json!({
        "root": "/r",
        "mode": "x",
        "modes": {"b": {}},
        "providers": {},
        "agents": {}
    }))
    .expect_err("unknown mode");
    assert_eq!(error.reason, "mode 'x' is not one of b");
}

#[test]
fn configuration_types_have_python_defaults_and_validators() {
    let provider: ProviderConfig = parse(json!({"kind": "mock", "reach": "machine"})).unwrap();
    assert_eq!(
        provider,
        ProviderConfig {
            kind: "mock".into(),
            reach: Reach::Machine,
            enabled: true,
            base_url: None,
            api_key_file: None,
            models: vec![],
            ocr: None,
            max_turns: None,
            max_per_day: None,
            max_usage: None,
            allowance_prefix: None,
        }
    );
    let external: ProviderConfig =
        parse(json!({"kind": "mock", "reach": "external"})).unwrap();
    assert_eq!(external.max_turns, Some(1));
    assert_eq!(external.max_per_day, None);
    let explicit: ProviderConfig =
        parse(json!({"kind": "opencode", "reach": "external", "max_turns": 4, "max_per_day": 3}))
            .unwrap();
    assert_eq!(explicit.max_turns, Some(4));
    assert_eq!(explicit.max_per_day, Some(3));
    for kind in ["claude", "codex", "antigravity", "grok"] {
        for reach in ["machine", "fhnw"] {
            let error = parse::<ProviderConfig>(json!({"kind": kind, "reach": reach}))
                .expect_err("subscription at local reach");
            assert_eq!(
                error.reason,
                format!("{kind} sends everything to its provider, so its reach has to be external")
            );
        }
    }
    for (kind, reach) in [
        ("opencode", "machine"),
        ("claude", "external"),
        ("codex", "external"),
        ("antigravity", "external"),
        ("grok", "external"),
        ("openai_api", "fhnw"),
        ("openai_api", "external"),
        ("mock", "machine"),
    ] {
        let provider: ProviderConfig =
            parse(json!({"kind": kind, "reach": reach})).expect("known provider kind");
        assert_eq!(provider.kind, kind);
        assert_eq!(provider.reach.to_string(), reach);
    }
    let antigravity: ProviderConfig =
        parse(json!({"kind": "antigravity", "reach": "external"})).unwrap();
    assert_eq!(
        (
            antigravity.max_turns,
            antigravity.max_per_day,
            antigravity.max_usage,
            antigravity.allowance_prefix.as_deref()
        ),
        (Some(1), None, None, Some("gemini"))
    );
    let prefixed: ProviderConfig = parse(json!({
        "kind": "antigravity",
        "reach": "external",
        "allowance_prefix": "3p"
    }))
    .unwrap();
    assert_eq!(prefixed.allowance_prefix.as_deref(), Some("3p"));
    let claude: ProviderConfig = parse(json!({
        "kind": "claude",
        "reach": "external",
        "max_usage": 0.95
    }))
    .unwrap();
    assert_eq!(claude.max_usage, Some(0.95));
    let error = parse::<ProviderConfig>(json!({
        "kind": "claude",
        "reach": "external",
        "max_usage": 0.99
    }))
    .expect_err("subscription above the allowance ceiling cap");
    assert_eq!(
        error.reason,
        "Input should be less than or equal to 0.95"
    );
    let error = parse::<ProviderConfig>(json!({"kind": "x", "reach": "machine"}))
        .expect_err("unknown kind");
    assert_eq!(
        error.reason,
        "Input should be 'opencode', 'claude', 'codex', 'antigravity', 'grok', 'openai_api' or 'mock'"
    );
    for (value, expected) in [
        (json!({"kind": "mock", "reach": "machine", "max_usage": 0}), "Input should be greater than 0"),
        (
            json!({"kind": "mock", "reach": "machine", "max_usage": -0.1}),
            "Input should be greater than 0",
        ),
        (
            json!({"kind": "mock", "reach": "machine", "max_usage": 0.9500001}),
            "Input should be less than or equal to 0.95",
        ),
        (
            json!({"kind": "mock", "reach": "machine", "max_usage": 1.0}),
            "Input should be less than or equal to 0.95",
        ),
        (
            json!({"kind": "mock", "reach": "machine", "allowance_prefix": 3}),
            "Input should be a valid string",
        ),
    ] {
        let error = parse::<ProviderConfig>(value).expect_err("invalid provider value");
        assert_eq!(error.reason, expected);
    }
    assert_eq!(
        parse::<ProviderConfig>(json!({
            "kind": "mock",
            "reach": "machine",
            "max_usage": 0.95,
            "allowance_prefix": "gemini"
        }))
        .unwrap()
        .max_usage,
        Some(0.95)
    );
    assert_eq!(
        parse::<ProviderConfig>(json!({
            "kind": "mock",
            "reach": "machine",
            "max_usage": null,
            "allowance_prefix": null
        }))
        .unwrap()
        .max_usage,
        None
    );
    assert!(
        parse::<ProviderConfig>(json!({
            "kind": "opencode",
            "reach": "fhnw",
            "base_url": "u",
            "api_key_file": "k",
            "ocr": "m"
        }))
        .is_ok()
    );
    for value in [
        json!({"kind": "opencode", "reach": "fhnw", "ocr": "m"}),
        json!({"kind": "opencode", "reach": "fhnw", "ocr": "m", "base_url": "u"}),
        json!({"kind": "opencode", "reach": "fhnw", "ocr": "m", "api_key_file": "k"}),
        json!({
            "kind": "opencode",
            "reach": "external",
            "ocr": "m",
            "base_url": "u",
            "api_key_file": "k"
        }),
    ] {
        let error = parse::<ProviderConfig>(value).expect_err("invalid ocr");
        assert_eq!(
            error.reason,
            "ocr needs base_url and api_key_file, and a reach that is not external"
        );
    }
    for field in ["max_turns", "max_per_day"] {
        let error = parse::<ProviderConfig>(json!({
            "kind": "mock",
            "reach": "machine",
            field: 0
        }))
        .expect_err("below one");
        assert_eq!(error.path, field);
        assert_eq!(error.reason, "Input should be greater than or equal to 1");
    }
    assert_eq!(
        parse::<ProviderConfig>(json!({"kind": "mock", "reach": "machine", "extra": 1}))
            .expect_err("unknown provider key")
            .reason,
        "Extra inputs are not permitted"
    );

    assert_eq!(
        parse::<Concurrency>(json!({})).unwrap(),
        Concurrency {
            requests: 8,
            builds: 4,
            max_load_per_cpu: 1.5,
            min_free_memory_mb: 4096,
            min_free_disk_mb: 10_240,
        }
    );
    assert_eq!(
        parse::<Concurrency>(json!({"builds": 33}))
            .unwrap_err()
            .reason,
        "Input should be less than or equal to 32"
    );
    assert_eq!(
        parse::<Concurrency>(json!({"builds": 0}))
            .unwrap_err()
            .reason,
        "Input should be greater than or equal to 1"
    );
    assert_eq!(
        parse::<Concurrency>(json!({"requests": 0}))
            .unwrap_err()
            .reason,
        "Input should be greater than or equal to 1"
    );
    assert_eq!(
        parse::<Concurrency>(json!({"max_load_per_cpu": 0}))
            .unwrap_err()
            .reason,
        "Input should be greater than 0"
    );
    assert_eq!(
        parse::<Concurrency>(json!({"extra": 1}))
            .expect_err("unknown concurrency key")
            .reason,
        "Extra inputs are not permitted"
    );

    assert_eq!(
        parse::<Timing>(json!({})).unwrap(),
        Timing {
            lease: 90.0,
            heartbeat: 20.0,
            tick: 5.0,
            premium_batch_window: 600.0,
            premium_batch_size: 5,
            review_batch_window: 45.0,
            review_batch_size: 4,
            message_wait: 3600.0,
        }
    );
    assert_eq!(
        parse::<Timing>(json!({"review_batch_window": 0}))
            .unwrap()
            .review_batch_window,
        0.0
    );
    assert_eq!(
        parse::<Timing>(json!({"review_batch_window": -0.1}))
            .unwrap_err()
            .reason,
        "Input should be greater than or equal to 0"
    );
    assert_eq!(
        parse::<Timing>(json!({"review_batch_window": "x"}))
            .unwrap_err()
            .reason,
        "Input should be a valid number, unable to parse string as a number"
    );
    assert_eq!(
        parse::<Timing>(json!({"review_batch_window": null}))
            .unwrap_err()
            .reason,
        "Input should be a valid number"
    );
    for size in [1, 10] {
        assert_eq!(
            parse::<Timing>(json!({"review_batch_size": size}))
                .unwrap()
                .review_batch_size,
            size
        );
    }
    assert_eq!(
        parse::<Timing>(json!({"review_batch_size": 0}))
            .unwrap_err()
            .reason,
        "Input should be greater than or equal to 1"
    );
    assert_eq!(
        parse::<Timing>(json!({"review_batch_size": 11}))
            .unwrap_err()
            .reason,
        "Input should be less than or equal to 10"
    );
    assert_eq!(
        parse::<Timing>(json!({"review_batch_size": null}))
            .unwrap_err()
            .reason,
        "Input should be a valid integer"
    );
    assert_eq!(
        parse::<Timing>(json!({"review_batch_size": 4.5}))
            .unwrap_err()
            .reason,
        "Input should be a valid integer, got a number with a fractional part"
    );
    assert_eq!(
        parse::<Computer>(json!({})).unwrap(),
        Computer {
            keep_awake: false,
            keep_awake_lid: false,
            keep_days: 14.0,
        }
    );
    assert!(
        parse::<Computer>(json!({"keep_awake_lid": true}))
            .unwrap()
            .keep_awake_lid
    );
    assert_eq!(
        parse::<Computer>(json!({"keep_awake_lid": 2}))
            .unwrap_err()
            .reason,
        "Input should be a valid boolean, unable to interpret input"
    );
    assert_eq!(
        parse::<Computer>(json!({"keep_awake_lid": null}))
            .unwrap_err()
            .reason,
        "Input should be a valid boolean"
    );
    assert_eq!(
        parse::<Computer>(json!({"keep_days": 0}))
            .unwrap_err()
            .reason,
        "Input should be greater than 0"
    );
    assert_eq!(
        parse::<Web>(json!({})).unwrap(),
        Web { port: 8765 }
    );
    assert_eq!(
        parse::<Web>(json!({"port": -1})).unwrap_err().reason,
        "Input should be greater than or equal to 0"
    );
    assert_eq!(
        parse::<Web>(json!({"port": 65_536}))
            .unwrap_err()
            .reason,
        "Input should be less than or equal to 65535"
    );
    assert_eq!(
        parse::<GitHub>(json!({})).unwrap(),
        GitHub {
            enabled: false,
            copilot: false,
            review_effort: Some("lite".into()),
            look_every: 30.0,
            wait_for_copilot: 1200.0,
            wait_for_checks: 3600.0,
            checks_appear_within: 60.0,
        }
    );
    assert_eq!(
        parse::<GitHub>(json!({"review_effort": null}))
            .unwrap()
            .review_effort,
        None
    );
    assert_eq!(
        parse::<Registries>(json!({})).unwrap(),
        Registries::default()
    );
    assert_eq!(
        parse::<Limits>(json!({})).unwrap(),
        Limits {
            memory_mb: 4096,
            cpus: 2.0,
            processes: 512,
            file_mb: 1536,
            tmp_mb: 1024,
            output_bytes: 4_000_000,
        }
    );
    for (name, value) in [
        ("Limits", parse::<Limits>(json!({"extra": 1})).map(|_| ())),
        ("Timing", parse::<Timing>(json!({"extra": 1})).map(|_| ())),
        ("Computer", parse::<Computer>(json!({"extra": 1})).map(|_| ())),
        ("Web", parse::<Web>(json!({"extra": 1})).map(|_| ())),
        ("GitHub", parse::<GitHub>(json!({"extra": 1})).map(|_| ())),
        ("Registries", parse::<Registries>(json!({"extra": 1})).map(|_| ())),
        (
            "Settings",
            parse::<Settings>(json!({
                "root": "/r",
                "extra": 1,
                "providers": {},
                "agents": {}
            }))
            .map(|_| ()),
        ),
    ] {
        assert_eq!(
            value.expect_err(name).reason,
            "Extra inputs are not permitted",
            "{name}"
        );
    }
    assert!(parse::<Registries>(json!({"hosts": [1]})).is_err());

    let with_build: Settings = parse(json!({
        "root": "/r",
        "build_sandbox": {"memory_mb": 1024, "cpus": 1.5},
        "providers": {},
        "agents": {}
    }))
    .unwrap();
    assert_eq!(
        with_build.build_limits(),
        Limits {
            memory_mb: 1024,
            cpus: 1.5,
            ..Limits::default()
        }
    );
    let fallback: Settings = parse(json!({
        "root": "/r",
        "sandbox": {"memory_mb": 2048},
        "build_sandbox": null,
        "providers": {},
        "agents": {}
    }))
    .unwrap();
    assert_eq!(fallback.build_sandbox, None);
    assert_eq!(fallback.build_limits().memory_mb, 2048);
    assert_eq!(
        parse::<Settings>(json!({
            "root": "/r",
            "build_sandbox": {},
            "providers": {},
            "agents": {}
        }))
        .unwrap()
        .build_sandbox,
        Some(Limits::default())
    );
    for value in [json!([1]), json!(5), json!("x"), json!(true)] {
        let error = parse::<Settings>(json!({
            "root": "/r",
            "build_sandbox": value,
            "providers": {},
            "agents": {}
        }))
        .expect_err("build_sandbox is not a table");
        assert_eq!(
            error.reason,
            "Input should be a valid dictionary or instance of Limits"
        );
    }
    let error = parse::<Settings>(json!({
        "root": "/r",
        "build_sandbox": {"memory": 2048},
        "providers": {},
        "agents": {}
    }))
    .expect_err("build_sandbox unknown key");
    assert_eq!(error.path, "build_sandbox.memory");
    assert_eq!(error.reason, "Extra inputs are not permitted");
    let error = parse::<Settings>(json!({
        "root": "/r",
        "build_sandbox": {"memory_mb": null},
        "providers": {},
        "agents": {}
    }))
    .expect_err("build_sandbox memory_mb is not an integer");
    assert_eq!(error.path, "build_sandbox.memory_mb");
    assert_eq!(error.reason, "Input should be a valid integer");
}

#[test]
fn load_merges_nested_tables_and_sorts_agents() {
    let root = root();
    write_agent(root.path(), &[]);
    fs::write(
        root.path().join("agents/zoe.toml"),
        "role = \"junior_tester\"\nprovider = \"p\"\nmodel = \"m\"\nresponsibilities = \"tests\"\n",
    )
    .unwrap();
    fs::write(
        root.path().join("config/local.toml"),
        "[concurrency]\nbuilds = 1\n[providers.p]\nenabled = false\n[providers.q]\nkind = \"mock\"\nreach = \"machine\"\n",
    )
    .unwrap();
    let settings = load(Some(root.path())).expect("load merged configuration");
    assert_eq!(
        settings.providers.keys().cloned().collect::<Vec<_>>(),
        ["p", "q"]
    );
    let p = settings.providers.get("p").expect("p");
    assert_eq!(p.kind, "mock");
    assert_eq!(p.reach, Reach::Fhnw);
    assert!(!p.enabled);
    assert_eq!(p.models, ["m"]);
    assert_eq!(settings.concurrency.builds, 1);
    assert_eq!(settings.concurrency.requests, 3);
    assert_eq!(
        settings.agents.keys().cloned().collect::<Vec<_>>(),
        ["ada", "zoe"]
    );
    let zoe = settings.agents.get("zoe").expect("zoe");
    assert_eq!(zoe.id, "zoe");
    assert_eq!(zoe.role, Role::JuniorTester);
    assert_eq!(zoe.turn_timeout, 1800);
    assert!(!zoe.can_write);
}

#[test]
fn load_reports_configuration_errors_with_root() {
    let root = root();
    fs::write(
        root.path().join("config/default.toml"),
        "mode = \"x\"\n[providers.p]\nkind = \"mock\"\nreach = \"machine\"\n",
    )
    .unwrap();
    let error = load(Some(root.path())).expect_err("unknown mode");
    assert!(matches!(error, ConfigError(_)));
    let text = error.to_string();
    assert!(
        text.starts_with(&format!("configuration in {}: ", root.path().display())),
        "{text}"
    );
    assert!(
        text.contains("mode 'x' is not one of balanced"),
        "{text}"
    );

    fs::write(
        root.path().join("config/default.toml"),
        "[providers.x]\nkind = \"claude\"\nreach = \"fhnw\"\n",
    )
    .unwrap();
    let error = load(Some(root.path())).expect_err("subscription at fhnw");
    assert!(
        error
            .to_string()
            .contains("claude sends everything to its provider, so its reach has to be external")
    );

    fs::write(root.path().join("config/default.toml"), "not = [valid\n").unwrap();
    assert!(load(Some(root.path())).is_err());

    let missing = tempfile::tempdir().unwrap();
    let error = load(Some(missing.path())).expect_err("missing default.toml");
    assert!(
        error
            .to_string()
            .starts_with(&format!("configuration in {}: ", missing.path().display()))
    );
}

#[test]
fn settings_fixture_from_common_loads() {
    let (_root, settings) = base::settings_fixture();
    assert_eq!(
        settings.providers.keys().cloned().collect::<Vec<_>>(),
        ["fhnw", "claude", "codex"]
    );
    assert_eq!(
        settings.agents.keys().cloned().collect::<Vec<_>>(),
        ["ada", "ben", "grace", "linus", "iris", "claude", "codex"]
    );
    assert_eq!(settings.reach("ada"), Reach::Fhnw);
    assert_eq!(settings.reach("claude"), Reach::External);
    assert_eq!(settings.providers.get("claude").unwrap().max_turns, Some(1));
    assert_eq!(settings.providers.get("claude").unwrap().max_per_day, None);
    assert_eq!(settings.providers.get("codex").unwrap().max_per_day, None);
    assert_eq!(settings.staff().get("ben-2").unwrap().id, "ben-2");
    assert!(settings.staff().get("claude-2").is_none());
    assert_eq!(base::provider_config("fhnw", None).max_turns, None);
    assert_eq!(base::provider_config("codex", Some(4)).max_turns, Some(4));
}

#[test]
fn policy_decisions_match_reference() {
    let base_job: Job = parse(json!({
        "id": "j",
        "project": "p",
        "objective": "o",
        "source_repo": "/r",
        "created_at": 1.0
    }))
    .unwrap();
    for reach in Reach::ALL {
        for policy in DataPolicy::ALL {
            for eligible in [false, true] {
                let (allowed, reason) = match reach {
                    Reach::Machine => (true, String::new()),
                    Reach::Fhnw if eligible => (true, String::new()),
                    Reach::Fhnw => (
                        false,
                        "the configuration does not allow Planet Express (`fhnw_allowed`)"
                            .to_string(),
                    ),
                    Reach::External if *policy == DataPolicy::ExternalAllowed => {
                        (true, String::new())
                    }
                    Reach::External => (
                        false,
                        format!(
                            "data policy is {policy}, so it may not go to an external provider"
                        ),
                    ),
                };
                let expected = Verdict { allowed, reason };
                assert_eq!(
                    decide(*reach, *policy, eligible),
                    expected,
                    "{reach}/{policy}/{eligible}"
                );
                let mut job = base_job.clone();
                job.fhnw_eligible = eligible;
                assert_eq!(judge(*reach, *policy, &job), expected);
                match require(*reach, *policy, &job) {
                    Ok(()) => assert!(allowed),
                    Err(error) => {
                        assert!(!allowed);
                        assert_eq!(error, PolicyViolation(expected.reason.clone()));
                        assert_eq!(error.to_string(), expected.reason);
                    }
                }
            }
        }
    }
    assert_eq!(Reach::Machine.to_string(), "machine");
    assert_eq!(Reach::Fhnw.to_string(), "fhnw");
    assert_eq!("external".parse::<Reach>().unwrap(), Reach::External);
    assert_eq!(
        "nope".parse::<Reach>().unwrap_err(),
        "'nope' is not a valid Reach"
    );
    assert_eq!(
        serde_json::to_value(Reach::Fhnw).unwrap(),
        json!("fhnw")
    );
    assert_eq!(
        parse::<Verdict>(json!({"allowed": true})).unwrap(),
        Verdict {
            allowed: true,
            reason: String::new()
        }
    );
    assert!(parse::<Verdict>(json!({"allowed": true, "extra": 1})).is_err());
}

#[test]
fn policy_strictest_and_inherit_match_reference() {
    use DataPolicy::{ExternalAllowed, LocalOnly, Unset};
    let cases: &[(&[DataPolicy], DataPolicy)] = &[
        (&[], Unset),
        (&[ExternalAllowed], ExternalAllowed),
        (&[Unset], Unset),
        (&[LocalOnly], LocalOnly),
        (&[ExternalAllowed, LocalOnly], LocalOnly),
        (&[LocalOnly, ExternalAllowed], LocalOnly),
        (&[ExternalAllowed, Unset], Unset),
        (&[Unset, ExternalAllowed], Unset),
        (&[LocalOnly, Unset], LocalOnly),
        (&[ExternalAllowed, ExternalAllowed], ExternalAllowed),
    ];
    for (policies, expected) in cases {
        assert_eq!(strictest(policies), *expected, "{policies:?}");
    }
    let inherit_cases = [
        (ExternalAllowed, ExternalAllowed, ExternalAllowed),
        (ExternalAllowed, LocalOnly, LocalOnly),
        (ExternalAllowed, Unset, ExternalAllowed),
        (LocalOnly, ExternalAllowed, LocalOnly),
        (LocalOnly, LocalOnly, LocalOnly),
        (LocalOnly, Unset, LocalOnly),
        (Unset, ExternalAllowed, Unset),
        (Unset, LocalOnly, LocalOnly),
        (Unset, Unset, Unset),
    ];
    for (parent, own, expected) in inherit_cases {
        assert_eq!(inherit(parent, own), expected, "{parent}/{own}");
    }
}

#[test]
fn settings_are_clone_and_send() {
    fn assert_send_clone<T: Send + Clone>() {}
    assert_send_clone::<Settings>();
    let (_root, settings) = base::settings_fixture();
    let clone = settings.clone();
    assert_eq!(settings, clone);
    let thread = std::thread::spawn(move || clone.mode);
    assert_eq!(thread.join().unwrap(), "balanced");
}

#[test]
fn staff_set_is_kept_by_type() {
    let agents = base::agents();
    let members: HashSet<String> = ["fhnw".to_string()].into_iter().collect();
    let staff = Staff::new(agents, members);
    assert_eq!(staff.len(), 7);
    assert!(staff.values().any(|agent| agent.id == "ben"));
}

#[test]
fn configuration_coerces_values_like_the_reference() {
    let root = root();
    write_agent(root.path(), &[]);
    fs::write(
        root.path().join("config/local.toml"),
        "[web]\nport = \"8080\"\n[providers.p]\nenabled = \"true\"\n",
    )
    .expect("write local.toml");
    let settings = load(Some(root.path())).expect("load coerced values");
    assert_eq!(settings.web.port, 8080);
    assert!(settings.providers.get("p").expect("p").enabled);

    let web: Web = parse(json!({"port": "8080"})).expect("string port");
    assert_eq!(web.port, 8080);
    let provider: ProviderConfig =
        parse(json!({"kind": "mock", "reach": "machine", "enabled": "false"}))
            .expect("string boolean");
    assert!(!provider.enabled);
    assert_eq!(
        parse::<Limits>(json!({"memory_mb": "1024", "cpus": "2.5"})).expect("limits"),
        Limits {
            memory_mb: 1024,
            cpus: 2.5,
            ..Limits::default()
        }
    );
    assert!(parse::<Registries>(json!({"enabled": "yes"})).unwrap().enabled);
    assert_eq!(
        parse::<Timing>(json!({"lease": "90", "premium_batch_size": "5"}))
            .expect("timing")
            .lease,
        90.0
    );
    assert!(parse::<Computer>(json!({"keep_awake": "yes"}))
        .expect("computer")
        .keep_awake);
    assert!(
        parse::<Computer>(json!({"keep_awake_lid": "yes"}))
            .expect("computer")
            .keep_awake_lid
    );
    assert_eq!(
        parse::<ProviderConfig>(json!({
            "kind": "mock",
            "reach": "machine",
            "max_usage": "0.9"
        }))
        .expect("provider")
        .max_usage,
        Some(0.9)
    );
    let timing = parse::<Timing>(json!({
        "review_batch_window": "45",
        "review_batch_size": "4"
    }))
    .expect("timing");
    assert_eq!(
        (timing.review_batch_window, timing.review_batch_size),
        (45.0, 4)
    );
    assert!(parse::<GitHub>(json!({"enabled": "true", "look_every": "30"}))
        .expect("github")
        .enabled);
}

#[test]
fn configuration_rejects_sequences_and_reports_enum_choices() {
    for (value, name) in [
        (json!([8080]), "Web"),
        (json!(["mock", "machine"]), "ProviderConfig"),
        (json!([1]), "Limits"),
        (json!(["x"]), "Registries"),
    ] {
        let error = match name {
            "Web" => parse::<Web>(value).unwrap_err(),
            "ProviderConfig" => parse::<ProviderConfig>(value).unwrap_err(),
            "Limits" => parse::<Limits>(value).unwrap_err(),
            _ => parse::<Registries>(value).unwrap_err(),
        };
        assert_eq!(
            error.reason,
            format!("Input should be a valid dictionary or instance of {name}")
        );
    }

    let error = parse::<ProviderConfig>(json!({"kind": "mock", "reach": "local"}))
        .expect_err("invalid reach");
    assert_eq!(error.path, "reach");
    assert_eq!(
        error.reason,
        "Input should be 'machine', 'fhnw' or 'external'"
    );

    let root = root();
    write_agent(root.path(), &[]);
    fs::write(root.path().join("config/local.toml"), "web = [8080]\n")
        .expect("write local.toml");
    let text = load(Some(root.path()))
        .expect_err("sequence form web")
        .to_string();
    assert!(
        text.contains("Input should be a valid dictionary or instance of Web"),
        "{text}"
    );

    fs::write(
        root.path().join("config/local.toml"),
        "[providers.p]\nreach = \"local\"\n",
    )
    .expect("write local.toml");
    let text = load(Some(root.path()))
        .expect_err("invalid reach")
        .to_string();
    assert!(
        text.contains("Input should be 'machine', 'fhnw' or 'external'"),
        "{text}"
    );
    assert!(!text.contains("is not a valid Reach"), "{text}");
}

#[test]
fn unreadable_agents_directory_is_an_error() {
    let root = root();
    fs::remove_dir(root.path().join("agents")).expect("remove agents folder");
    fs::write(root.path().join("agents"), "not a directory").expect("replace agents with file");
    let error = load(Some(root.path())).expect_err("agents is not a directory");
    assert!(
        error.to_string().contains("agents"),
        "{}",
        error
    );
}
