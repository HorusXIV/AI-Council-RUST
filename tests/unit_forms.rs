mod common;

use std::str::FromStr;

use ai_council::models::{
    ChangeType, DataPolicy, Level, Role, TaskContract, TaskKind, TurnResult, parse,
};
use ai_council::orchestrator::prompts::PLANNING;
use ai_council::orchestrator::forms::{
    self, FormError, MAX_TASKS, Rescue, SCHEMAS, answer, read_advice, read_judgement, read_plan,
    read_rescue,
};
use serde_json::{Value, json};

fn merge(base: &mut Value, extra: Value) {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, item) in extra {
            base.insert(key.clone(), item.clone());
        }
    }
}

fn merged(mut base: Value, extra: Value) -> Value {
    merge(&mut base, extra);
    base
}

fn parent() -> TaskContract {
    parse(json!({
        "objective": "build it",
        "kind": "plan",
        "permitted_paths": ["src/**", "docs/a.md"],
        "acceptance_paths": ["tests/**"],
        "data_policy": "local_only",
        "deadline": 5.0
    }))
    .expect("valid parent contract")
}

fn item(key: &str, more: Value) -> Value {
    let mut value = json!({
        "key": key,
        "objective": "do",
        "kind": "implement",
        "permitted_paths": ["src/a.py"],
        "risk": "low"
    });
    merge(&mut value, more);
    value
}

fn plain_item(key: &str) -> Value {
    item(key, json!({}))
}

fn turn(text: &str) -> TurnResult {
    parse(json!({"outcome": "ok", "text": text})).expect("valid turn result")
}

fn structured(value: Value) -> TurnResult {
    parse(json!({"outcome": "ok", "structured": value})).expect("valid turn result")
}

fn plan_with(items: Vec<Value>, parent: &TaskContract, more: Value) -> Result<forms::Plan, FormError> {
    let mut form = json!({"summary": "s", "tasks": items});
    merge(&mut form, more);
    read_plan(&structured(form), parent)
}

fn plan(items: Vec<Value>, parent: &TaskContract) -> Result<forms::Plan, FormError> {
    plan_with(items, parent, json!({}))
}

fn said(text: &str) -> Option<Value> {
    answer(&turn(text))
}

fn rescue_contract() -> TaskContract {
    parse(json!({
        "objective": "o",
        "permitted_paths": ["src/**", "tests/**"],
        "acceptance_paths": ["tests/given.py"]
    }))
    .expect("valid rescue contract")
}

fn rescue(fixed: &[&str], more: Value) -> Result<Rescue, FormError> {
    let mut form = json!({
        "explanation": "The sum was wrong.",
        "files": [],
        "edits": [],
        "checks": []
    });
    merge(&mut form, more);
    read_rescue(&structured(form), &rescue_contract(), fixed)
}

fn file_form(path: &str) -> Value {
    json!({"files": [{"path": path, "content": "x"}]})
}

#[test]
fn test_the_answer_is_the_outermost_object_at_the_end() {
    let form = json!({"advice": "use {x}", "steps": [{"a": 1}, {"b": {}}]});
    let encoded = serde_json::to_string(&form).unwrap();
    assert_eq!(
        said(&format!(
            "First {{thoughts}} and {{}}.\n```json\n{encoded}\n```\n"
        )),
        Some(form.clone())
    );
    assert_eq!(said(&encoded), Some(form.clone()));
    assert_eq!(said(&format!("{encoded} Hope this helps!")), None);
    assert_eq!(said("no form"), None);
    assert_eq!(said(""), None);
}

#[test]
fn test_tasks_inherit_what_the_person_decided() {
    let top = parent();
    let found = plan(
        vec![
            plain_item("a"),
            item(
                "b",
                json!({
                    "depends_on": ["a"],
                    "kind": "document",
                    "change": "docs",
                    "checks": ["make x"],
                    "risk": "medium"
                }),
            ),
        ],
        &top,
    )
    .unwrap();
    assert_eq!(found.graph.tasks.len(), 3);
    let a = &found.graph.tasks[0];
    let b = &found.graph.tasks[1];
    let whole = &found.graph.tasks[2];
    assert_eq!(a.contract.role, Role::JuniorDeveloper);
    assert_eq!(b.contract.role, Role::Documentation);
    assert_eq!(b.contract.change, Some(ChangeType::Docs));
    assert_eq!(b.contract.validation[0].run, "make x");
    assert_eq!(b.contract.risk, Level::Medium);
    for task in [a, b, whole] {
        let contract = &task.contract;
        assert_eq!(contract.data_policy, DataPolicy::LocalOnly);
        assert_eq!(contract.deadline, Some(5.0));
        assert_eq!(contract.acceptance_paths, vec!["tests/**".to_string()]);
    }
    assert_eq!(whole.key, "whole");
    assert_eq!(whole.depends_on, vec!["b".to_string()]);
    assert_eq!(whole.contract.permitted_paths, top.permitted_paths);
}

#[test]
fn test_without_checks_of_the_whole_there_is_no_last_task() {
    let top: TaskContract = parse(json!({"objective": "o", "kind": "plan"})).unwrap();
    assert_eq!(plan(vec![plain_item("a")], &top).unwrap().graph.tasks.len(), 1);
}

#[test]
fn test_files_that_must_exist_are_checked_at_the_end() {
    let top: TaskContract =
        parse(json!({"objective": "o", "kind": "plan", "required_artifacts": ["docs/a.md"]}))
            .unwrap();
    let found = plan(vec![plain_item("a")], &top).unwrap();
    let whole = &found.graph.tasks[1];
    assert_eq!(whole.key, "whole");
    assert_eq!(whole.contract.required_artifacts, vec!["docs/a.md".to_string()]);
}

#[test]
fn test_a_plan_can_only_raise_the_risk() {
    for least in Level::ALL {
        let mut top = parent();
        top.risk = *least;
        let found = plan(
            vec![plain_item("a"), item("b", json!({"risk": "high"}))],
            &top,
        )
        .unwrap();
        assert_eq!(found.graph.tasks[0].contract.risk, *least);
        assert_eq!(found.graph.tasks[1].contract.risk, Level::High);
    }
}

#[test]
fn test_only_the_person_permits_test_configuration() {
    let mut wide = parent();
    wide.permitted_paths = vec!["**".to_string()];
    let error = plan(
        vec![item(
            "a",
            json!({"permitted_paths": ["src/a.py", "pyproject.toml"]}),
        )],
        &wide,
    )
    .unwrap_err();
    assert!(error.to_string().contains("only the person can permit"));
    let mut named = parent();
    named.permitted_paths = vec!["**".to_string(), "pyproject.toml".to_string()];
    let found = plan(
        vec![item("a", json!({"permitted_paths": ["pyproject.toml"]}))],
        &named,
    )
    .unwrap();
    assert_eq!(
        found.graph.tasks[0].contract.permitted_paths,
        vec!["pyproject.toml".to_string()]
    );
}

#[test]
fn test_unusable_plans() {
    let mut too_many = Vec::new();
    for index in 0..=MAX_TASKS {
        too_many.push(plain_item(&index.to_string()));
    }
    let cases: Vec<(Vec<Value>, String)> = vec![
        (vec![], "between 1 and".to_string()),
        (
            too_many,
            format!("between 1 and {MAX_TASKS} tasks"),
        ),
        (
            vec![item(
                "a",
                json!({"permitted_paths": ["src/a.py", "**"]}),
            )],
            "outside of what may be changed".to_string(),
        ),
        (
            vec![item(
                "a",
                json!({"permitted_paths": ["src/../setup.py"]}),
            )],
            "src/../setup.py".to_string(),
        ),
        (
            vec![item("a", json!({"kind": "review"}))],
            "unknown kind 'review'".to_string(),
        ),
        (
            vec![item("a", json!({"kind": "plan"}))],
            "unknown kind 'plan'".to_string(),
        ),
        (
            vec![item("a", json!({"depends_on": ["z"]}))],
            "unknown dependencies".to_string(),
        ),
        (
            vec![
                item("a", json!({"depends_on": ["b"]})),
                item("b", json!({"depends_on": ["a"]})),
            ],
            "circular".to_string(),
        ),
        (
            vec![plain_item("a"), plain_item("a")],
            "unique".to_string(),
        ),
        (
            vec![plain_item("whole")],
            "unique".to_string(),
        ),
        (
            vec![plain_item("a b")],
            "key".to_string(),
        ),
        (
            vec![item("a", json!({"objective": ""}))],
            "objective".to_string(),
        ),
        (
            vec![item("a", json!({"risk": "none"}))],
            "not a valid Level".to_string(),
        ),
        (
            vec![json!({"key": "a"})],
            "required form".to_string(),
        ),
        (
            vec![json!("a")],
            "required form".to_string(),
        ),
    ];
    for (items, message) in cases {
        let error = plan(items, &parent()).unwrap_err();
        assert!(
            error.to_string().contains(&message),
            "{message:?} not in {error}"
        );
    }
}

#[test]
fn test_no_plan_at_all() {
    let top = parent();
    for result in [
        turn("Sure!"),
        structured(json!({"x": 1})),
    ] {
        assert!(read_plan(&result, &top).is_err());
    }
}

#[test]
fn test_advice() {
    let text = "So:\n{\"advice\": \"look at a.py\", \"needs_person\": false}";
    assert_eq!(read_advice(&turn(text)).unwrap().advice, "look at a.py");
    for bad in [
        "",
        "{\"advice\": \" \", \"needs_person\": false}",
        "{\"needs_person\": true}",
    ] {
        assert!(read_advice(&turn(bad)).is_err(), "{bad}");
    }
}

#[test]
fn test_a_rescue() {
    let files = json!([
        {"path": "src/new.py", "content": "x = 1\n"},
        {"path": "src/old.py", "content": null}
    ]);
    let edits = json!([
        {"path": "src/a.py", "old": "1", "new": "2"},
        {"path": "src/a.py", "old": "3", "new": ""}
    ]);
    let found = rescue(&[], json!({"files": files, "edits": edits})).unwrap();
    let file_values: Vec<(String, Option<String>)> = found
        .files
        .iter()
        .map(|file| (file.path.clone(), file.content.clone()))
        .collect();
    assert_eq!(
        file_values,
        vec![
            ("src/new.py".to_string(), Some("x = 1\n".to_string())),
            ("src/old.py".to_string(), None),
        ]
    );
    let edit_values: Vec<(String, String)> = found
        .edits
        .iter()
        .map(|edit| (edit.old.clone(), edit.new.clone()))
        .collect();
    assert_eq!(
        edit_values,
        vec![
            ("1".to_string(), "2".to_string()),
            ("3".to_string(), String::new()),
        ]
    );
    assert!(found.checks.is_empty());
    assert_eq!(
        rescue(
            &["make test"],
            json!({"checks": ["ruff check", "make test", "ruff check"]})
        )
        .unwrap()
        .checks,
        vec!["ruff check".to_string(), "make test".to_string()]
    );
}

#[test]
fn test_a_rescue_that_is_not_possible() {
    let cases: Vec<(Value, &str)> = vec![
        (json!({}), "nothing"),
        (
            merged(file_form("src/a.py"), json!({"explanation": " "})),
            "explanation",
        ),
        (
            merged(file_form("src/a.py"), json!({"explanation": null})),
            "explanation",
        ),
        (file_form("/src/a.py"), "/src/a.py"),
        (file_form("src/../a.py"), "src/../a.py"),
        (file_form("src//a.py"), "src//a.py"),
        (file_form("src/.Git/config"), "src/.Git/config"),
        (file_form(""), "path"),
        (file_form("setup.py"), "setup.py"),
        (file_form("tests/given.py"), "tests/given.py"),
        (
            json!({"files": [
                {"path": "src/a.py", "content": "x"},
                {"path": "src/a.py", "content": "x"}
            ]}),
            "src/a.py",
        ),
        (
            merged(
                file_form("src/a.py"),
                json!({"edits": [{"path": "src/a.py", "old": "a", "new": "b"}]}),
            ),
            "src/a.py",
        ),
        (
            json!({"edits": [{"path": "docs/a.md", "old": "a", "new": "b"}]}),
            "docs/a.md",
        ),
        (
            json!({"edits": [{"path": "src/a.py", "old": "", "new": "b"}]}),
            "src/a.py",
        ),
        (
            json!({"edits": [{"path": "src/a.py", "old": "b", "new": "b"}]}),
            "src/a.py",
        ),
        (json!({"checks": ["make lint"]}), "make test"),
        (json!({"checks": ["make test", " "]}), "check"),
        (json!({"files": "all"}), "files"),
    ];
    for (form, said) in cases {
        let error = rescue(&["make test"], form).unwrap_err();
        assert!(
            error.to_string().contains(said),
            "{said:?} not in {error}"
        );
    }
}

#[test]
fn test_no_rescue_at_all() {
    let top = parent();
    assert!(
        read_rescue(
            &turn("I would do it."),
            &top,
            &[] as &[&str]
        )
        .is_err()
    );
}

fn with_files(schema: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "need_files": {"type": "array", "items": {"type": "string"}},
            "answer": {"anyOf": [schema, {"type": "null"}]}
        },
        "required": ["need_files", "answer"],
        "additionalProperties": false
    })
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    }
}

/// Both providers refuse schemas in which an object leaves properties open or optional.
fn strict(schema: &Value) {
    if schema.get("type").and_then(Value::as_str) == Some("object") {
        assert_eq!(schema["additionalProperties"], json!(false));
        let properties = schema["properties"].as_object().unwrap();
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert_eq!(
            required,
            properties.keys().map(String::as_str).collect::<Vec<_>>()
        );
        for inner in properties.values() {
            strict(inner);
        }
    }
    let items = schema.get("items").cloned().unwrap_or(Value::Null);
    let any_of = schema
        .get("anyOf")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for inner in std::iter::once(items).chain(any_of) {
        if truthy(&inner) {
            strict(&inner);
        }
    }
}

#[test]
fn test_schemas_are_strict() {
    for kind in TaskKind::ALL {
        if let Some(schema) = SCHEMAS.get(kind) {
            strict(&with_files(schema.clone()));
        }
    }
}

#[test]
fn test_schemas_match_python() {
    let reference: Value =
        serde_json::from_str(include_str!("fixtures/forms/schemas.json")).unwrap();
    let wrapped: Value = serde_json::from_str(include_str!("fixtures/forms/wrapped.json")).unwrap();
    let entries = reference.as_object().unwrap();
    assert_eq!(SCHEMAS.len(), entries.len());
    for (name, expected) in entries {
        let kind = TaskKind::from_str(name).unwrap();
        let actual = SCHEMAS.get(&kind).expect("schema for kind");
        assert_eq!(actual, expected, "schema for {name}");
        assert_eq!(&with_files(actual.clone()), &wrapped[name], "wrapped {name}");
    }
}

#[test]
fn test_a_judgement_says_something_about_every_comment() {
    let cases: &[(&[i64], bool)] = &[
        (&[1, 2], true),
        (&[2, 1], true),
        (&[1], false),
        (&[1, 1, 2], false),
        (&[1, 3], false),
    ];
    for (ids, fine) in cases {
        let comments: Vec<Value> = ids
            .iter()
            .map(|id| json!({"id": id, "valid": true, "reason": "r"}))
            .collect();
        let form = json!({"decision": "merge", "reason": "r", "comments": comments});
        let result = structured(form);
        assert_eq!(read_judgement(&result, None).unwrap().decision, "merge");
        if *fine {
            let found = read_judgement(&result, Some(&[1, 2])).unwrap();
            assert_eq!(
                found.comments.iter().map(|opinion| opinion.id).collect::<Vec<_>>(),
                *ids
            );
        } else {
            let error = read_judgement(&result, Some(&[1, 2])).unwrap_err();
            assert!(error.to_string().contains("1, 2"));
        }
    }
}

#[test]
fn test_the_planner_knows_how_many_tasks_there_may_be() {
    let items: Vec<Value> = (0..MAX_TASKS)
        .map(|index| plain_item(&index.to_string()))
        .collect();
    assert!(PLANNING.contains(&format!("at most {MAX_TASKS}.")));
    assert!(!plan(items, &parent()).unwrap().graph.tasks.is_empty());
}
