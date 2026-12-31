use ai_council::models::{
    ALONE, Author, Budget, ChangeType, CommandResult, DataPolicy, Decision, Evidence, Gauge, HELP,
    INTERNAL, Invalid, Job, JobState, Level, Message, MessageType, Milestone, MilestoneState, Mode,
    Outcome, Pull, PullState, RepoGlob, ReviewNeed, Role, SUBSCRIPTION_REQUESTS,
    SUBSCRIPTION_TOKENS, Task, TaskContract, TaskGraph, TaskKind, TaskSpec, TaskState, TurnResult,
    Usage, ValidationCommand, ValidationReport, Violation, new_id, now, parse,
};
use serde_json::{Value, json};
use std::str::FromStr;

fn contract_json() -> Value {
    json!({"objective": "x"})
}

#[test]
fn enums_cover_all_values_in_declaration_order() {
    assert_eq!(
        TaskState::ALL
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>(),
        [
            "PENDING",
            "READY",
            "RUNNING",
            "WAITING_MESSAGE",
            "WAITING_DEPENDENCY",
            "WAITING_QUOTA",
            "NEEDS_HELP",
            "VALIDATING",
            "REVIEWING",
            "COMPLETED",
            "FAILED",
            "CANCELLED",
            "NEEDS_APPROVAL",
        ]
    );
    assert_eq!(
        JobState::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        ["ACTIVE", "PAUSED", "FINISHED", "CANCELLED"]
    );
    assert_eq!(
        TaskKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        [
            "implement",
            "test",
            "research",
            "document",
            "review",
            "reply",
            "plan",
            "advice",
            "rescue",
            "judge",
            "replan",
            "replan_review",
            "milestone_plan",
        ]
    );
    assert_eq!(
        Role::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        [
            "chief_architect",
            "senior_engineer",
            "senior_reviewer",
            "research_consultant",
            "junior_developer",
            "junior_tester",
            "junior_debugger",
            "junior_explorer",
            "junior_reviewer",
            "documentation_specialist",
            "ocr_specialist",
        ]
    );
    assert_eq!(
        Level::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        ["low", "medium", "high"]
    );
    assert_eq!(
        DataPolicy::ALL
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>(),
        ["external_allowed", "local_only", "unset"]
    );
    assert_eq!(
        MessageType::ALL
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>(),
        [
            "question",
            "finding",
            "blocker",
            "decision",
            "review_request",
            "handoff",
            "answer",
        ]
    );
    assert_eq!(
        ChangeType::ALL
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>(),
        ["feat", "fix", "refactor", "docs", "test", "chore"]
    );
    assert_eq!(
        Evidence::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        ["observed", "inferred"]
    );
    assert_eq!(
        Outcome::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        [
            "ok",
            "error",
            "timeout",
            "quota",
            "unavailable",
            "auth",
            "budget",
            "cancelled",
            "interrupted",
        ]
    );
    assert_eq!(
        ReviewNeed::ALL
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>(),
        ["none", "peer", "premium"]
    );
    assert_eq!(
        PullState::ALL
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>(),
        [
            "working",
            "reviewing",
            "judging",
            "fixing",
            "merging",
            "person",
            "merged",
            "closed",
        ]
    );
    assert_eq!(
        MilestoneState::ALL
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>(),
        ["WAITING", "RUNNING", "COMPLETED", "FAILED", "CANCELLED"]
    );

    for kind in TaskKind::ALL {
        assert_eq!(kind.to_string(), kind.as_str());
        assert_eq!(kind.as_str().parse::<TaskKind>().unwrap(), *kind);
        let encoded = serde_json::to_value(kind).unwrap();
        assert_eq!(encoded, json!(kind.as_str()));
        assert_eq!(serde_json::from_value::<TaskKind>(encoded).unwrap(), *kind);
    }
    assert_eq!(
        "nope".parse::<TaskKind>().unwrap_err(),
        "'nope' is not a valid TaskKind"
    );
    assert_eq!(
        serde_json::from_value::<TaskKind>(json!("nope"))
            .unwrap_err()
            .to_string(),
        "'nope' is not a valid TaskKind"
    );
    assert_eq!(ChangeType::from_str("feat").unwrap(), ChangeType::Feat);
    assert_eq!(
        Role::from_str("junior_developer").unwrap(),
        Role::JuniorDeveloper
    );
    assert_eq!(
        TaskState::from_str("WAITING_MESSAGE").unwrap(),
        TaskState::WaitingMessage
    );
    assert_eq!(TaskState::Pending.to_string(), "PENDING");
    assert_eq!(TaskState::Pending.as_str(), "PENDING");
}

#[test]
fn constants_match_python() {
    assert_eq!(
        INTERNAL,
        &[
            TaskKind::Review,
            TaskKind::Reply,
            TaskKind::Advice,
            TaskKind::Rescue,
            TaskKind::Replan,
            TaskKind::ReplanReview
        ]
    );
    assert_eq!(HELP, &[TaskKind::Advice, TaskKind::Rescue]);
    assert_eq!(
        ALONE,
        &[
            "task.rescued",
            "task.restarted",
            "task.remarks",
            "task.unreviewed",
            "task.split",
            "job.replanned",
            "coffee.idea_adopted"
        ]
    );
    assert_eq!(SUBSCRIPTION_REQUESTS, 200);
    assert_eq!(SUBSCRIPTION_TOKENS, 2_000_000);
}

#[test]
fn defaults_match_python() {
    let budget = Budget::default();
    assert_eq!(
        serde_json::to_value(&budget).unwrap(),
        json!({
            "max_attempts": 3,
            "turn_timeout": 1800,
            "max_tokens": null,
            "max_requests": null,
            "junior_messages": 20,
            "premium_messages": 3,
            "max_children": 4
        })
    );
    let contract: TaskContract = parse(contract_json()).unwrap();
    assert_eq!(contract.objective, "x");
    assert_eq!(contract.specification, "");
    assert_eq!(contract.kind, TaskKind::Implement);
    assert_eq!(contract.change, None);
    assert_eq!(contract.role, Role::JuniorDeveloper);
    assert_eq!(contract.agent, None);
    assert_eq!(contract.permitted_paths, vec!["**".to_string()]);
    assert!(contract.acceptance_paths.is_empty());
    assert!(contract.validation.is_empty());
    assert!(contract.acceptance_criteria.is_empty());
    assert!(contract.required_artifacts.is_empty());
    assert_eq!(contract.complexity, Level::Low);
    assert_eq!(contract.risk, Level::Medium);
    assert_eq!(contract.data_policy, DataPolicy::Unset);
    assert_eq!(contract.deadline, None);
    assert_eq!(contract.budget, budget);

    let mode = Mode::default();
    assert_eq!(mode.low, ReviewNeed::Premium);
    assert_eq!(mode.medium, ReviewNeed::Premium);
    assert_eq!(mode.high, ReviewNeed::Premium);
    assert!(mode.advice);
    assert_eq!(mode.extensions, 0);
    assert!(mode.accept);
    assert_eq!(mode.rescues, 0);
    assert_eq!(mode.restarts, 0);
    assert_eq!(mode.rounds, None);
    assert!(!mode.alone);
    assert!(!mode.plan);
    assert_eq!(parse::<Mode>(json!({})).unwrap(), mode);

    let usage = Usage::default();
    assert_eq!(
        (usage.requests, usage.input_tokens, usage.output_tokens),
        (0, 0, 0)
    );
    assert_eq!(usage.total(), 0);
    assert_eq!(
        Usage {
            requests: 2,
            input_tokens: 100,
            output_tokens: 25
        } + Usage {
            requests: 3,
            input_tokens: 50,
            output_tokens: 75
        },
        Usage {
            requests: 5,
            input_tokens: 150,
            output_tokens: 100
        }
    );
    assert_eq!(
        (Usage {
            input_tokens: 150,
            output_tokens: 100,
            ..Usage::default()
        })
        .total(),
        250
    );

    let resolved: TurnResult = parse(json!({"outcome": "ok"})).unwrap();
    assert_eq!(resolved.text, "");
    assert_eq!(resolved.structured, None);
    assert_eq!(resolved.session_id, None);
    assert_eq!(resolved.usage, Usage::default());
    assert_eq!(resolved.detail, "");
    assert_eq!(resolved.retry_at, None);

    let validation: ValidationReport = parse(json!({"passed": false})).unwrap();
    assert_eq!(validation.commit, None);
    assert!(validation.violations.is_empty());
    assert!(validation.commands.is_empty());
    assert!(validation.changed_paths.is_empty());
    assert!(!validation.needs_review);
    assert_eq!(validation.fingerprint, "");
    assert_eq!(validation.patch_path, None);

    let job: Job = parse(json!({
        "id": "j1",
        "project": "p",
        "objective": "o",
        "source_repo": "/repo",
        "created_at": 1.0
    }))
    .unwrap();
    assert_eq!(job.mode, "balanced");
    assert_eq!(job.base_commit, "");
    assert_eq!(job.data_policy, DataPolicy::Unset);
    assert!(!job.fhnw_eligible);
    assert!(!job.github);
    assert!(!job.copilot);
    assert!(job.tools.is_empty());
    assert_eq!(job.state, JobState::Active);
    assert_eq!(job.deadline, None);

    let pull: Pull = parse(json!({
        "job_id": "j1",
        "repository": "o/r",
        "base": "main",
        "since": 1.0
    }))
    .unwrap();
    assert_eq!(pull.branch, "");
    assert_eq!(pull.head, "");
    assert_eq!(pull.number, None);
    assert_eq!(pull.url, "");
    assert_eq!(pull.title, "");
    assert_eq!(pull.state, PullState::Working);
    assert_eq!(pull.note, "");
    assert_eq!(pull.next_look, 0.0);
    assert_eq!(pull.failures, 0);
    assert_eq!(pull.task_id, None);
    assert_eq!(pull.asked, 0.0);
    assert_eq!(pull.review, "");
    assert_eq!(pull.judged, "");
    assert_eq!(pull.rounds, 0);
    assert!(!pull.again);

    let task: Task = parse(json!({
        "id": "t1",
        "job_id": "j1",
        "contract": {"objective": "x"},
        "state": "PENDING",
        "created_at": 1.0,
        "updated_at": 2.0
    }))
    .unwrap();
    assert_eq!(task.parent_id, None);
    assert_eq!(task.depth, 0);
    assert_eq!(task.reason, "");
    assert_eq!(task.priority, 0);
    assert_eq!(task.agent_id, None);
    assert_eq!(task.attempts, 0);
    assert_eq!(task.interruptions, 0);
    assert_eq!(task.spent_before, 0);
    assert_eq!(task.not_before, 0.0);
    assert_eq!(task.lease_owner, None);
    assert_eq!(task.lease_expires, None);
    assert_eq!(task.commit, None);

    let message: Message = parse(json!({
        "id": "m1",
        "job_id": "j1",
        "task_id": "t1",
        "thread_id": "th1",
        "sender": "ada",
        "recipient": "ben",
        "type": "finding",
        "body": "hello",
        "data_policy": "unset",
        "created_at": 1.0
    }))
    .unwrap();
    assert_eq!(message.reply_to, None);
    assert_eq!(message.evidence, Evidence::Inferred);
    assert!(message.refs.is_empty());
    assert!(!message.urgent);
    assert_eq!(message.read_at, None);
    assert_eq!(message.acked_at, None);

    let decision: Decision = parse(json!({
        "id": "d1",
        "job_id": "j1",
        "author": "vera",
        "title": "title",
        "body": "body",
        "data_policy": "local_only",
        "created_at": 1.0
    }))
    .unwrap();
    assert_eq!(decision.task_id, None);
    assert_eq!(decision.supersedes, None);

    let agent = parse::<ai_council::models::AgentDef>(json!({
        "id": "ada",
        "role": "junior_developer",
        "provider": "p",
        "model": "m",
        "responsibilities": "r"
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&agent).unwrap(),
        json!({
            "id": "ada",
            "role": "junior_developer",
            "provider": "p",
            "model": "m",
            "effort": null,
            "responsibilities": "r",
            "tools": [],
            "can_write": false,
            "elastic": false,
            "turn_timeout": 1800
        })
    );

    let gauge: Gauge = parse(json!({"limit": 4})).unwrap();
    assert_eq!(gauge.in_flight, 0);
    assert_eq!(gauge.waiting, 0);
    assert_eq!(gauge.speed, None);
    assert_eq!(gauge.normal_speed, None);
}

#[test]
fn string_and_list_limits_count_characters() {
    let long_ok = "é".repeat(4000);
    assert!(parse::<TaskContract>(json!({"objective": long_ok})).is_ok());
    let err = parse::<TaskContract>(json!({"objective": "é".repeat(4001)})).unwrap_err();
    assert_eq!(err.path, "objective");
    assert_eq!(err.reason, "String should have at most 4000 characters");
    let err = parse::<TaskContract>(json!({"objective": ""})).unwrap_err();
    assert_eq!(err.path, "objective");
    assert_eq!(err.reason, "String should have at least 1 character");

    let spec_ok = "😀".repeat(60_000);
    assert!(parse::<TaskContract>(json!({"objective": "x", "specification": spec_ok})).is_ok());
    let err =
        parse::<TaskContract>(json!({"objective": "x", "specification": "😀".repeat(60_001)}))
            .unwrap_err();
    assert_eq!(err.path, "specification");
    assert_eq!(err.reason, "String should have at most 60000 characters");

    let err = parse::<ValidationCommand>(json!({"run": ""})).unwrap_err();
    assert_eq!(err.path, "run");
    assert_eq!(err.reason, "String should have at least 1 character");
    assert!(parse::<ValidationCommand>(json!({"run": "x".repeat(5000)})).is_ok());

    let graph = TaskGraph {
        tasks: (0..200)
            .map(|index| TaskSpec {
                key: format!("t{index}"),
                depends_on: vec![],
                priority: 0,
                contract: TaskContract {
                    objective: "x".to_string(),
                    ..parse(contract_json()).unwrap()
                },
            })
            .collect(),
    };
    assert_eq!(
        parse::<TaskGraph>(serde_json::to_value(graph).unwrap())
            .unwrap()
            .tasks
            .len(),
        200
    );
    let too_many = json!({
        "tasks": (0..201)
            .map(|index| json!({"key": format!("t{index}"), "contract": contract_json()}))
            .collect::<Vec<_>>()
    });
    let err = parse::<TaskGraph>(too_many).unwrap_err();
    assert_eq!(err.path, "tasks");
    assert_eq!(
        err.reason,
        "List should have at most 200 items after validation, not 201"
    );
    let err = parse::<TaskGraph>(json!({"tasks": []})).unwrap_err();
    assert_eq!(err.path, "tasks");
    assert_eq!(
        err.reason,
        "List should have at least 1 item after validation, not 0"
    );
}

#[test]
fn each_numeric_limit_holds_on_deserialize() {
    let cases: &[(&str, Value, &str, &str)] = &[
        (
            "validation timeout low",
            json!({"run": "x", "timeout": 0}),
            "timeout",
            "Input should be greater than or equal to 1",
        ),
        (
            "validation timeout high",
            json!({"run": "x", "timeout": 7201}),
            "timeout",
            "Input should be less than or equal to 7200",
        ),
    ];
    for (name, value, path, reason) in cases {
        let err = parse::<ValidationCommand>(value.clone()).unwrap_err();
        assert_eq!(
            (err.path.as_str(), err.reason.as_str()),
            (*path, *reason),
            "{name}"
        );
    }
    assert!(parse::<ValidationCommand>(json!({"run": "x", "timeout": 1})).is_ok());
    assert!(parse::<ValidationCommand>(json!({"run": "x", "timeout": 7200})).is_ok());

    let budget_cases: &[(&str, &str, i64, &str)] = &[
        (
            "max_attempts",
            "min",
            0,
            "Input should be greater than or equal to 1",
        ),
        (
            "max_attempts",
            "max",
            11,
            "Input should be less than or equal to 10",
        ),
        (
            "turn_timeout",
            "min",
            9,
            "Input should be greater than or equal to 10",
        ),
        (
            "turn_timeout",
            "max",
            14_401,
            "Input should be less than or equal to 14400",
        ),
        (
            "max_tokens",
            "min",
            999,
            "Input should be greater than or equal to 1000",
        ),
        (
            "max_requests",
            "min",
            0,
            "Input should be greater than or equal to 1",
        ),
        (
            "junior_messages",
            "min",
            -1,
            "Input should be greater than or equal to 0",
        ),
        (
            "premium_messages",
            "min",
            -1,
            "Input should be greater than or equal to 0",
        ),
        (
            "max_children",
            "min",
            -1,
            "Input should be greater than or equal to 0",
        ),
    ];
    for (field, _side, value, reason) in budget_cases {
        let mut object = serde_json::Map::new();
        object.insert((*field).to_string(), json!(value));
        let err = parse::<Budget>(Value::Object(object)).unwrap_err();
        assert_eq!(err.path, *field);
        assert_eq!(err.reason, *reason);
    }
    assert_eq!(
        parse::<Budget>(json!({"max_tokens": null, "max_requests": null}))
            .unwrap()
            .max_tokens,
        None
    );
    assert!(
        parse::<Budget>(json!({
            "max_attempts": 1,
            "turn_timeout": 10,
            "max_tokens": 1000,
            "max_requests": 1,
            "junior_messages": 0,
            "premium_messages": 0,
            "max_children": 0
        }))
        .is_ok()
    );
    assert!(
        parse::<Budget>(json!({
            "max_attempts": 10,
            "turn_timeout": 14_400
        }))
        .is_ok()
    );

    let spec_cases: &[(&str, i64, &str)] = &[
        (
            "priority",
            -101,
            "Input should be greater than or equal to -100",
        ),
        ("priority", 101, "Input should be less than or equal to 100"),
    ];
    for (field, value, reason) in spec_cases {
        let mut object = serde_json::Map::new();
        object.insert("key".to_string(), json!("a"));
        object.insert("contract".to_string(), contract_json());
        object.insert((*field).to_string(), json!(value));
        let err = parse::<TaskSpec>(Value::Object(object)).unwrap_err();
        assert_eq!(err.path, *field);
        assert_eq!(err.reason, *reason);
    }
    assert!(
        parse::<TaskSpec>(json!({"key": "a", "priority": -100, "contract": contract_json()}))
            .is_ok()
    );
    assert!(
        parse::<TaskSpec>(json!({"key": "a", "priority": 100, "contract": contract_json()}))
            .is_ok()
    );

    for (field, bad, reason) in [
        ("extensions", -1, "Input should be greater than or equal to 0"),
        ("extensions", 4, "Input should be less than or equal to 3"),
        ("rescues", 6, "Input should be less than or equal to 5"),
        ("restarts", -1, "Input should be greater than or equal to 0"),
        ("rounds", -1, "Input should be greater than or equal to 0"),
    ] {
        let mut object = serde_json::Map::new();
        object.insert(field.to_string(), json!(bad));
        let err = parse::<Mode>(Value::Object(object)).unwrap_err();
        assert_eq!(err.path, field);
        assert_eq!(err.reason, reason);
    }
    for (field, bad) in [("rescues", 6), ("restarts", 6)] {
        let err = parse::<Mode>(json!({field: bad})).unwrap_err();
        assert_eq!(err.path, field);
        assert_eq!(err.reason, "Input should be less than or equal to 5");
    }
    assert!(parse::<Mode>(json!({"extensions": 0})).is_ok());
    assert!(parse::<Mode>(json!({"extensions": 3})).is_ok());
    assert!(parse::<Mode>(json!({"rescues": 5, "restarts": 5, "rounds": 0})).is_ok());
    assert!(
        parse::<Mode>(json!({"rounds": null}))
            .unwrap()
            .rounds
            .is_none()
    );

    for bad in [9, 14_401] {
        let reason = if bad == 9 {
            "Input should be greater than or equal to 10"
        } else {
            "Input should be less than or equal to 14400"
        };
        let mut object = serde_json::Map::new();
        object.insert("id".to_string(), json!("ada"));
        object.insert("role".to_string(), json!("junior_developer"));
        object.insert("provider".to_string(), json!("p"));
        object.insert("model".to_string(), json!("m"));
        object.insert("responsibilities".to_string(), json!("r"));
        object.insert("turn_timeout".to_string(), json!(bad));
        let err = parse::<ai_council::models::AgentDef>(Value::Object(object)).unwrap_err();
        assert_eq!(err.path, "turn_timeout");
        assert_eq!(err.reason, reason);
    }
    assert!(
        parse::<ai_council::models::AgentDef>(json!({
            "id": "ada",
            "role": "junior_developer",
            "provider": "p",
            "model": "m",
            "responsibilities": "r",
            "turn_timeout": 14_400
        }))
        .is_ok()
    );
}

#[test]
fn patterns_and_repo_globs_are_checked() {
    for key in ["a", "A.b-c_0", &"x".repeat(60)] {
        assert!(parse::<TaskSpec>(json!({"key": key, "contract": contract_json()})).is_ok());
    }
    for key in ["", "a b", "a/b", "é", &"x".repeat(61), "a\n"] {
        let err = parse::<TaskSpec>(json!({"key": key, "contract": contract_json()})).unwrap_err();
        assert_eq!(err.path, "key");
        assert_eq!(
            err.reason,
            "String should match pattern '^[A-Za-z0-9_.-]{1,60}$'"
        );
    }
    for id in ["ab", "a-1", "a", "abc123-x"] {
        if id == "a" {
            assert!(
                parse::<ai_council::models::AgentDef>(json!({
                    "id": id,
                    "role": "junior_developer",
                    "provider": "p",
                    "model": "m",
                    "responsibilities": "r"
                }))
                .is_err()
            );
            continue;
        }
        assert!(
            parse::<ai_council::models::AgentDef>(json!({
                "id": id,
                "role": "junior_developer",
                "provider": "p",
                "model": "m",
                "responsibilities": "r"
            }))
            .is_ok()
        );
    }
    for id in ["A1", "1a", "a_1", "éa", &format!("a{}", "b".repeat(41))] {
        let err = parse::<ai_council::models::AgentDef>(json!({
            "id": id,
            "role": "junior_developer",
            "provider": "p",
            "model": "m",
            "responsibilities": "r"
        }))
        .unwrap_err();
        assert_eq!(err.path, "id");
        assert_eq!(
            err.reason,
            "String should match pattern '^[a-z][a-z0-9-]{1,40}$'"
        );
    }

    for good in [
        "**",
        "src/**/*.rs",
        "./a",
        "a/./b",
        "a//b",
        "a/..hidden",
        "a\\..\\b",
        "é/😀",
        "./",
    ] {
        let value: Value = serde_json::to_value(TaskContract {
            objective: "x".to_string(),
            permitted_paths: vec![good.to_string()],
            ..parse(contract_json()).unwrap()
        })
        .unwrap();
        let parsed = parse::<TaskContract>(value.clone()).unwrap();
        assert_eq!(
            parsed.permitted_paths,
            vec![good.to_string()],
            "glob {good:?}"
        );
        let err = parse::<TaskContract>(json!({
            "objective": "x",
            "acceptance_paths": [good],
        }));
        assert!(err.is_ok());
    }
    for bad in [
        "", "/abs", "//abs", "/", "../x", "a/../b", "a/..", "..", "a/./../b", "a\0b", "\0",
    ] {
        let err = parse::<TaskContract>(json!({
            "objective": "x",
            "permitted_paths": ["ok", bad]
        }))
        .unwrap_err();
        assert_eq!(err.path, "permitted_paths[1]");
        assert_eq!(
            err.reason,
            format!(
                "must be a relative path inside the repository: {}",
                ai_council::compat::repr_str(bad)
            )
        );
        let err = parse::<TaskContract>(json!({
            "objective": "x",
            "required_artifacts": [bad]
        }))
        .unwrap_err();
        assert_eq!(err.path, "required_artifacts[0]");
    }
    let _: RepoGlob = "src/**".to_string();
    assert_eq!(
        ai_council::models::relative_glob("../secret").unwrap_err(),
        "must be a relative path inside the repository: '../secret'"
    );
    assert_eq!(
        ai_council::models::relative_glob("src/**").unwrap(),
        "src/**"
    );
}

#[test]
fn task_graph_checks_keys_dependencies_and_cycles() {
    let one = || TaskContract {
        objective: "x".to_string(),
        ..parse(contract_json()).unwrap()
    };
    let duplicate = json!({
        "tasks": [
            {"key": "a", "contract": contract_json()},
            {"key": "a", "contract": contract_json()},
        ]
    });
    let err = parse::<TaskGraph>(duplicate).unwrap_err();
    assert_eq!(err.reason, "task keys must be unique");

    let unknown = json!({
        "tasks": [
            {"key": "a", "depends_on": ["z", "b"], "contract": contract_json()},
        ]
    });
    let err = parse::<TaskGraph>(unknown).unwrap_err();
    assert_eq!(err.reason, "unknown dependencies: ['b', 'z']");

    let circular = json!({
        "tasks": [
            {"key": "b", "depends_on": ["a"], "contract": contract_json()},
            {"key": "a", "depends_on": ["b"], "contract": contract_json()},
            {"key": "c", "contract": contract_json()},
        ]
    });
    let err = parse::<TaskGraph>(circular).unwrap_err();
    assert_eq!(err.reason, "circular dependency among: ['a', 'b']");

    let self_cycle = json!({
        "tasks": [{"key": "a", "depends_on": ["a"], "contract": contract_json()}],
    });
    assert_eq!(
        parse::<TaskGraph>(self_cycle).unwrap_err().reason,
        "circular dependency among: ['a']"
    );

    let good = json!({
        "tasks": [
            {"key": "b", "depends_on": ["a"], "contract": contract_json()},
            {"key": "a", "contract": contract_json()},
            {"key": "c", "depends_on": ["a", "b"], "contract": contract_json()},
        ]
    });
    let graph = parse::<TaskGraph>(good).unwrap();
    assert_eq!(graph.tasks.len(), 3);
    assert_eq!(graph.tasks[0].contract, one());

    // More than two in a cycle and a chain are reported as Python does.
    let three = json!({
        "tasks": [
            {"key": "a", "depends_on": ["c"], "contract": contract_json()},
            {"key": "b", "depends_on": ["a"], "contract": contract_json()},
            {"key": "c", "depends_on": ["b"], "contract": contract_json()},
            {"key": "d", "contract": contract_json()},
        ]
    });
    assert_eq!(
        parse::<TaskGraph>(three).unwrap_err().reason,
        "circular dependency among: ['a', 'b', 'c']"
    );
}

#[test]
fn mode_rules_and_review() {
    let err = parse::<Mode>(json!({"high": "peer"})).unwrap_err();
    assert_eq!(
        err.reason,
        "changes of high risk need a premium review in every mode"
    );
    let err = parse::<Mode>(json!({"high": "none"})).unwrap_err();
    assert_eq!(
        err.reason,
        "changes of high risk need a premium review in every mode"
    );
    let err = parse::<Mode>(json!({"low": "premium", "medium": "peer"})).unwrap_err();
    assert_eq!(
        err.reason,
        "medium risk needs at least the review of low risk"
    );
    let err =
        parse::<Mode>(json!({"low": "peer", "medium": "none", "high": "premium"})).unwrap_err();
    assert_eq!(
        err.reason,
        "medium risk needs at least the review of low risk"
    );

    let mode = parse::<Mode>(json!({
        "low": "none",
        "medium": "peer",
        "high": "premium",
        "advice": false,
        "extensions": 3,
        "accept": false,
        "rescues": 2,
        "restarts": 1,
        "rounds": 3,
        "alone": true,
        "plan": true
    }))
    .unwrap();
    assert_eq!(mode.review(Level::Low), ReviewNeed::None);
    assert_eq!(mode.review(Level::Medium), ReviewNeed::Peer);
    assert_eq!(mode.review(Level::High), ReviewNeed::Premium);
    assert_eq!(mode.extensions, 3);
    assert_eq!(Mode::default().review(Level::High), ReviewNeed::Premium);

    let mode = parse::<Mode>(json!({"low": "peer", "medium": "peer"})).unwrap();
    assert_eq!(mode.low, ReviewNeed::Peer);
    assert_eq!(mode.medium, ReviewNeed::Peer);
}

#[test]
fn task_contract_writes() {
    let contract: TaskContract = parse(contract_json()).unwrap();
    for (kind, expected) in [
        (TaskKind::Implement, true),
        (TaskKind::Test, true),
        (TaskKind::Document, true),
        (TaskKind::Research, false),
        (TaskKind::Review, false),
        (TaskKind::Reply, false),
        (TaskKind::Plan, false),
        (TaskKind::Advice, false),
        (TaskKind::Rescue, false),
        (TaskKind::Judge, false),
        (TaskKind::Replan, false),
        (TaskKind::ReplanReview, false),
        (TaskKind::MilestonePlan, false),
    ] {
        let mut value = serde_json::to_value(&contract).unwrap();
        value["kind"] = json!(kind.as_str());
        assert_eq!(
            parse::<TaskContract>(value).unwrap().writes(),
            expected,
            "{kind}"
        );
    }
}

#[test]
fn milestone_defaults_limits_and_round_trip() {
    let minimal = json!({
        "id": "m1",
        "parent_job_id": "j1",
        "key": "feat-a",
        "title": "Feature a",
        "specification": "Spec",
        "contract": {"objective": "x"},
        "depends_on": ["feat-0"],
        "created_at": 1.0,
        "updated_at": 2.0
    });
    let milestone: Milestone = parse(minimal.clone()).unwrap();
    assert_eq!(milestone.child_job_id, None);
    assert_eq!(milestone.state, MilestoneState::Waiting);
    assert_eq!(milestone.reason, "");
    assert_eq!(
        serde_json::to_value(&milestone).unwrap(),
        json!({
            "id": "m1",
            "parent_job_id": "j1",
            "key": "feat-a",
            "title": "Feature a",
            "specification": "Spec",
            "contract": {
                "objective": "x",
                "specification": "",
                "kind": "implement",
                "change": null,
                "role": "junior_developer",
                "agent": null,
                "permitted_paths": ["**"],
                "acceptance_paths": [],
                "validation": [],
                "acceptance_criteria": [],
                "required_artifacts": [],
                "complexity": "low",
                "risk": "medium",
                "data_policy": "unset",
                "deadline": null,
                "budget": {
                    "max_attempts": 3,
                    "turn_timeout": 1800,
                    "max_tokens": null,
                    "max_requests": null,
                    "junior_messages": 20,
                    "premium_messages": 3,
                    "max_children": 4
                }
            },
            "depends_on": ["feat-0"],
            "child_job_id": null,
            "state": "WAITING",
            "reason": "",
            "created_at": 1.0,
            "updated_at": 2.0
        })
    );

    let filled: Milestone = parse(json!({
        "id": "m1",
        "parent_job_id": "j1",
        "key": "A.b-c_0",
        "title": "é",
        "specification": "",
        "contract": {"objective": "x"},
        "depends_on": [],
        "child_job_id": "j2",
        "state": "COMPLETED",
        "reason": "done",
        "created_at": 1.0,
        "updated_at": 2.0
    }))
    .unwrap();
    assert_eq!(filled.child_job_id.as_deref(), Some("j2"));
    assert_eq!(filled.state, MilestoneState::Completed);
    assert_eq!(filled.reason, "done");
    assert_eq!(
        parse::<Milestone>(serde_json::to_value(&filled).unwrap()).unwrap(),
        filled
    );

    let mut bad = minimal.clone();
    bad["title"] = json!("");
    let err = parse::<Milestone>(bad).unwrap_err();
    assert_eq!(err.path, "title");
    assert_eq!(err.reason, "String should have at least 1 character");

    let mut bad = minimal.clone();
    bad["title"] = json!(" ");
    assert!(parse::<Milestone>(bad).is_ok());

    for key in ["a".to_string(), "x".repeat(60)] {
        let mut good = minimal.clone();
        good["key"] = json!(key);
        assert_eq!(parse::<Milestone>(good).unwrap().key, key);
    }
    for key in ["", "a b", "a/b", &"x".repeat(61)] {
        let mut bad = minimal.clone();
        bad["key"] = json!(key);
        let err = parse::<Milestone>(bad).unwrap_err();
        assert_eq!(err.path, "key");
        assert_eq!(
            err.reason,
            "String should match pattern '^[A-Za-z0-9_.-]{1,60}$'"
        );
    }

    let mut bad = minimal.clone();
    bad["extra"] = json!(true);
    assert!(parse::<Milestone>(bad).is_err());
    let mut bad = minimal.clone();
    bad.as_object_mut().unwrap().remove("specification");
    assert!(parse::<Milestone>(bad).is_err());
    let mut bad = minimal;
    bad["contract"] = json!({"objective": ""});
    let err = parse::<Milestone>(bad).unwrap_err();
    assert_eq!(err.path, "contract.objective");
    assert_eq!(err.reason, "String should have at least 1 character");
}

#[test]
fn unknown_fields_are_refused_with_path_and_reason() {
    let err = parse::<TaskContract>(json!({"objective": "x", "extra": 1})).unwrap_err();
    assert!(!err.reason.is_empty());
    assert_eq!(
        parse::<TaskContract>(json!({"objective": "x", "budget": {"nope": 1}}))
            .unwrap_err()
            .path,
        "budget.nope"
    );
    assert!(parse::<Mode>(json!({"unknown": true})).is_err());
    assert!(parse::<TaskGraph>(json!({"tasks": [], "extra": 1})).is_err());
    assert!(parse::<Usage>(json!({"requests": 1, "extra": 2})).is_err());
    assert!(parse::<ValidationCommand>(json!({"run": "x", "timeout": 1.0})).is_err());
    assert!(parse::<Budget>(json!({"max_attempts": "3"})).is_err());
    assert!(parse::<TaskContract>(json!({"objective": "x", "kind": "unknown"})).is_err());
    assert!(parse::<TaskContract>(json!({"specification": ""})).is_err());
}

#[test]
fn parse_reports_nested_paths_and_validator_text() {
    let err = parse::<TaskContract>(json!({
        "objective": "x",
        "budget": {"max_attempts": 0}
    }))
    .unwrap_err();
    assert_eq!(
        err,
        Invalid {
            path: "budget.max_attempts".to_string(),
            reason: "Input should be greater than or equal to 1".to_string(),
        }
    );
    assert_eq!(
        err.to_string(),
        "budget.max_attempts: Input should be greater than or equal to 1"
    );
    let err = parse::<TaskGraph>(json!({
        "tasks": [{"key": "a", "contract": {"objective": ""}}]
    }))
    .unwrap_err();
    assert_eq!(err.path, "tasks[0].contract.objective");
    assert_eq!(err.reason, "String should have at least 1 character");

    let err = parse::<Mode>(json!({"high": "peer"})).unwrap_err();
    assert_eq!(err.path, ".");
    assert_eq!(
        err.to_string(),
        ".: changes of high risk need a premium review in every mode"
    );
    let err = parse::<TaskGraph>(json!({
        "tasks": [
            {"key": "a", "depends_on": ["a"], "contract": {"objective": "x"}}
        ]
    }))
    .unwrap_err();
    assert_eq!(err.path, ".");
    assert_eq!(err.to_string(), ".: circular dependency among: ['a']");
}

#[test]
fn author_display_and_round_trip() {
    let author = Author {
        name: "Ada (m)".to_string(),
        email: "ada@ai-council.invalid".to_string(),
    };
    assert_eq!(author.to_string(), "Ada (m) <ada@ai-council.invalid>");
    let encoded = serde_json::to_string(&author).unwrap();
    assert_eq!(
        encoded,
        r#"{"name":"Ada (m)","email":"ada@ai-council.invalid"}"#
    );
    assert_eq!(serde_json::from_str::<Author>(&encoded).unwrap(), author);
    assert!(serde_json::from_str::<Author>(r#"{"name":"a","email":"b","extra":1}"#).is_err());
}

#[test]
fn validation_summary_text_and_shortening() {
    let report: ValidationReport = parse(json!({"passed": true})).unwrap();
    assert_eq!(report.summary(None), "passed");
    assert_eq!(report.summary(Some(6000)), "passed");
    assert_eq!(report.summary(Some(0)), "[... shortened ...]\npassed");

    let report = ValidationReport {
        passed: false,
        commit: Some("abc".to_string()),
        violations: vec![
            Violation {
                path: "src/a.rs".to_string(),
                rule: "protected path".to_string(),
            },
            Violation {
                path: "tests/x".to_string(),
                rule: "acceptance path changed".to_string(),
            },
        ],
        commands: vec![
            CommandResult {
                run: "cargo test".to_string(),
                exit_code: 101,
                passed: false,
                seconds: 2.5,
                output_tail: "boom".to_string(),
            },
            CommandResult {
                run: "cargo fmt --check".to_string(),
                exit_code: 0,
                passed: true,
                seconds: 0.1,
                output_tail: "ok".to_string(),
            },
        ],
        changed_paths: vec!["src/a.rs".to_string()],
        needs_review: false,
        fingerprint: "fp".to_string(),
        patch_path: None,
    };
    let full = "- src/a.rs: protected path\n- tests/x: acceptance path changed\n`cargo test` failed with exit code 101:\nboom";
    assert_eq!(report.summary(None), full);
    assert_eq!(report.summary(Some(1000)), full);
    assert_eq!(report.summary(Some(full.chars().count())), full);
    let shortened = report.summary(Some(10));
    assert_eq!(
        shortened,
        format!("[... shortened ...]\n{}", &full[full.len() - 10..])
    );
    assert_eq!(
        report.summary(Some(0)),
        format!("[... shortened ...]\n{full}")
    );

    // The limit counts characters, not bytes.
    let unicode_report = ValidationReport {
        passed: false,
        commit: None,
        violations: vec![Violation {
            path: "é😀".to_string(),
            rule: "ü".to_string(),
        }],
        commands: vec![],
        changed_paths: vec![],
        needs_review: false,
        fingerprint: String::new(),
        patch_path: None,
    };
    let text = "- é😀: ü";
    assert_eq!(unicode_report.summary(Some(text.chars().count())), text);
    let tail: String = text.chars().skip(text.chars().count() - 3).collect();
    assert_eq!(
        unicode_report.summary(Some(3)),
        format!("[... shortened ...]\n{tail}")
    );

    let passed_but_failed_command = ValidationReport {
        passed: false,
        commit: None,
        violations: vec![],
        commands: vec![CommandResult {
            run: "check".to_string(),
            exit_code: 2,
            passed: false,
            seconds: 1.0,
            output_tail: "err".to_string(),
        }],
        changed_paths: vec![],
        needs_review: false,
        fingerprint: String::new(),
        patch_path: None,
    };
    assert_eq!(
        passed_but_failed_command.summary(None),
        "`check` failed with exit code 2:\nerr"
    );
}

#[test]
fn python_fixtures_round_trip() {
    let contract_text =
        std::fs::read_to_string("tests/fixtures/models/task_contract.json").unwrap();
    let contract_value: Value = serde_json::from_str(&contract_text).unwrap();
    let contract: TaskContract = parse(contract_value.clone()).unwrap();
    assert_eq!(serde_json::to_value(&contract).unwrap(), contract_value);
    assert_eq!(serde_json::to_string(&contract).unwrap(), contract_text);
    assert_eq!(
        parse::<TaskContract>(serde_json::to_value(&contract).unwrap()).unwrap(),
        contract
    );

    let report_text =
        std::fs::read_to_string("tests/fixtures/models/validation_report.json").unwrap();
    let report_value: Value = serde_json::from_str(&report_text).unwrap();
    let report: ValidationReport = parse(report_value.clone()).unwrap();
    assert_eq!(serde_json::to_value(&report).unwrap(), report_value);
    assert_eq!(serde_json::to_string(&report).unwrap(), report_text);
    assert_eq!(
        parse::<ValidationReport>(serde_json::to_value(&report).unwrap()).unwrap(),
        report
    );
}

#[test]
fn structured_is_an_optional_json_value() {
    let result: TurnResult = parse(json!({
        "outcome": "ok",
        "structured": {"answer": [1, null, "é"]}
    }))
    .unwrap();
    assert_eq!(result.structured, Some(json!({"answer": [1, null, "é"]})));
    assert_eq!(
        serde_json::to_value(&result).unwrap()["structured"],
        json!({"answer": [1, null, "é"]})
    );
    assert_eq!(
        parse::<TurnResult>(json!({"outcome": "ok", "structured": null}))
            .unwrap()
            .structured,
        None
    );
    assert_eq!(
        parse::<TurnResult>(json!({"outcome": "ok", "structured": "text"}))
            .unwrap()
            .structured,
        Some(json!("text"))
    );
}

#[test]
fn now_and_new_id_have_the_python_shape() {
    let before = now();
    let id = new_id("job");
    let after = now();
    assert!(before <= after);
    let rest = id.strip_prefix("job-").unwrap();
    assert_eq!(rest.len(), 19);
    assert!(
        rest.chars()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
    );
    let millis = u64::from_str_radix(&rest[..11], 16).unwrap();
    assert!(millis as f64 >= (before * 1000.0).floor());
    assert!(millis as f64 <= (after * 1000.0).ceil());
    let other = new_id("job");
    assert_ne!(id, other);
    assert_eq!(other.strip_prefix("job-").unwrap().len(), 19);
    assert_eq!(new_id("task").split('-').next(), Some("task"));
}
