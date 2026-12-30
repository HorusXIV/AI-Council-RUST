//! The talk before the office works alone.

mod common;

use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::path::Path;

use async_trait::async_trait;
use serde_json::{Value, json};

use ai_council::compat::json_dumps;
use ai_council::models::{TaskContract, parse};
use ai_council::outline::{
    ASKING, AT_ONCE, Ask, FormError, OUTLINE, Outline, Person, QUESTIONS, Talk, WRITING,
    contract_fields, hold, overview, questions, write,
};
use ai_council::security::reading::MAX_AT_ONCE;

use common::base::KEY;

fn form() -> Value {
    json!({
        "objective": "Add a cache",
        "specification": "At most 10.",
        "permitted_paths": ["src/**"],
        "checks": ["make test"],
        "acceptance_criteria": ["It is faster."],
    })
}

fn merge(mut base: Value, updates: Value) -> Value {
    let fields = base.as_object_mut().expect("form object");
    for (key, value) in updates.as_object().expect("update object") {
        fields.insert(key.clone(), value.clone());
    }
    base
}

fn q(texts: &[&str]) -> Value {
    let questions: Vec<Value> = texts
        .iter()
        .map(|text| json!({"question": text, "suggestion": format!("{text} yes")}))
        .collect();
    json!({"questions": questions})
}

/// Gives one answer after the other and keeps the questions.
struct Model {
    answers: VecDeque<Value>,
    prompts: Vec<String>,
    schemas: Vec<Value>,
}

impl Model {
    fn new(answers: Vec<Value>) -> Self {
        Model {
            answers: answers.into(),
            prompts: Vec::new(),
            schemas: Vec::new(),
        }
    }
}

#[async_trait(?Send)]
impl Ask for Model {
    type Error = String;

    async fn ask(&mut self, prompt: &str, schema: &Value) -> Result<String, String> {
        self.prompts.push(prompt.to_string());
        self.schemas.push(schema.clone());
        let answer = self.answers.pop_front().expect("an answer");
        Ok(match answer {
            Value::String(text) => text,
            other => json_dumps(&other),
        })
    }
}

struct Lea {
    answers: VecDeque<String>,
    asked: Vec<(String, String)>,
    said: Vec<String>,
    seen: Vec<Outline>,
}

impl Lea {
    fn new(answers: Vec<&str>) -> Self {
        Lea {
            answers: answers.into_iter().map(str::to_string).collect(),
            asked: Vec::new(),
            said: Vec::new(),
            seen: Vec::new(),
        }
    }
}

impl Person for Lea {
    fn say(&mut self, text: &str) {
        self.said.push(text.to_string());
    }

    fn ask(&mut self, question: &str, suggestion: &str) -> String {
        self.asked
            .push((question.to_string(), suggestion.to_string()));
        let answer = self.answers.pop_front().expect("an answer");
        if answer.is_empty() {
            suggestion.to_string()
        } else {
            answer
        }
    }

    fn show(&mut self, outline: &Outline) {
        self.seen.push(outline.clone());
    }
}

fn write_tree(root: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = root.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent folder");
        }
        fs::write(path, text).expect("write file");
    }
}

#[test]
fn test_what_is_told_about_a_project() {
    let tmp = tempfile::tempdir().unwrap();
    write_tree(
        tmp.path(),
        &[
            ("pyproject.toml", "[project]"),
            ("README.md", "A shop."),
            ("src/a.py", "x = 1"),
            ("src/README.md", "inner"),
            (".env", "TOKEN=1"),
        ],
    );
    let text = overview(tmp.path(), None, None, Some(20)).unwrap();
    assert!(text.find("src/a.py") < text.find("A shop."));
    assert!(text.find("A shop.") < text.find("[project]"));
    assert!(text.ends_with("What the other files of this list contain is not shown here."));
    for hidden in [
        "x = 1",
        "inner",
        "TOKEN",
        ".env",
        "Cargo.toml",
        "no such file",
    ] {
        assert!(!text.contains(hidden), "{hidden} was shown:\n{text}");
    }
}

#[test]
fn test_all_of_a_small_project_is_told() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    for n in 0..=MAX_AT_ONCE {
        fs::write(
            tmp.path().join("src").join(format!("{n}.py")),
            format!("x = {n}\n"),
        )
        .unwrap();
    }
    fs::write(tmp.path().join("README.md"), "A shop.").unwrap();
    fs::write(tmp.path().join(".env"), "TOKEN=1").unwrap();
    let text = overview(tmp.path(), Some("/old/"), Some("Old files:"), None).unwrap();
    assert!(text.starts_with("Old files:\n/old/README.md\n"));
    assert!(text.find("A shop.") < text.find("x = 0\n"));
    for n in 0..=MAX_AT_ONCE {
        let expected = format!("File /old/src/{n}.py:\n```\nx = {n}\n");
        assert!(text.contains(&expected), "missing {expected:?}:\n{text}");
    }
    assert!(!text.contains("not shown") && !text.contains("TOKEN"));
    fs::write(tmp.path().join("uv.lock"), "y".repeat(100_000)).unwrap();
    let text = overview(tmp.path(), None, None, None).unwrap();
    assert!(text.contains("x = 0\n"));
    assert!(!text.contains("yyy") && text.ends_with("is not shown here."));
}

#[tokio::test]
async fn test_questions() {
    let mut model = Model::new(vec![q(&[
        "How big?", "How old?", "a", "b", "c", "d", "e", "f",
    ])]);
    let talk = Talk {
        wish: format!("A cache {KEY}"),
        answers: vec![("How old?".to_string(), "a day".to_string())],
        ..Default::default()
    };
    let found = questions(&mut model, "a shop", &talk).await.unwrap();
    let expected = ["How big?", "a", "b", "c", "d", "e", "f"]
        .into_iter()
        .take(AT_ONCE)
        .collect::<Vec<_>>();
    assert_eq!(
        found
            .iter()
            .map(|item| item.question.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(found[0].suggestion, "How big? yes");
    let prompt = &model.prompts[0];
    assert!(prompt.find(ASKING) < prompt.find("The project:\na shop"));
    assert!(prompt.find("The project:\na shop") < prompt.find("The person wants:\nA cache"));
    assert!(prompt.contains("Questions and answers:\n- How old?\n  a day"));
    assert!(!prompt.contains(KEY));
    assert_eq!(model.schemas, vec![(*QUESTIONS).clone()]);
    assert!(!prompt.contains("last text") && !prompt.contains("last answer"));
}

#[tokio::test]
async fn test_an_answer_that_is_no_form_is_asked_for_again() {
    let bads = [
        ("Sure!", "Expecting value: line 1 column 1 (char 0)"),
        ("[]", "the answer is not a JSON object"),
        (
            r#"{"questions": [{"question": ""}]}"#,
            "questions.0.question: String should have at least 1 character",
        ),
        (
            r#"{"questions": 1}"#,
            "questions: Input should be a valid list",
        ),
    ];
    for (bad, expected) in bads {
        let mut model = Model::new(vec![json!(bad), q(&["How big?"])]);
        let talk = Talk {
            wish: "w".to_string(),
            ..Default::default()
        };
        assert_eq!(questions(&mut model, "p", &talk).await.unwrap().len(), 1);
        let rest = model.prompts[1]
            .split(&model.prompts[0])
            .nth(1)
            .expect("the retry prompt has the first as prefix");
        assert_eq!(
            rest,
            format!("\n\nYour last answer could not be used: {expected}")
        );

        let mut bad_model = Model::new(vec![json!(bad), json!(bad)]);
        let result = questions(&mut bad_model, "p", &talk).await;
        assert!(
            matches!(result, Err(FormError::Outline(_))),
            "{bad:?}: {result:?}"
        );
    }
}

fn retry_reason(model: &Model) -> String {
    let rest = model.prompts[1]
        .split(&model.prompts[0])
        .nth(1)
        .expect("the retry prompt has the first as prefix");
    rest.strip_prefix("\n\nYour last answer could not be used: ")
        .expect("the retry reason")
        .to_string()
}

#[tokio::test]
async fn test_validation_and_json_reasons_match_the_reference() {
    let talk = Talk {
        wish: "w".to_string(),
        ..Default::default()
    };
    let question_cases = [
        (
            r#"{"questions":[{"question":"How big?","priority":1}]}"#,
            "questions.0.priority: Extra inputs are not permitted",
        ),
        (
            r#"{"questions":["How big?"]}"#,
            "questions.0: Input should be a valid dictionary or instance of Question",
        ),
        (
            r#"{"questions":[{"question":""},{"question":""}]}"#,
            "questions.0.question: String should have at least 1 character; questions.1.question: String should have at least 1 character",
        ),
        (
            r#"{"questions":[{"question":""},{"question":""},{"question":""},{"question":""},{"question":""},{"question":""}]}"#,
            "questions.0.question: String should have at least 1 character; questions.1.question: String should have at least 1 character; questions.2.question: String should have at least 1 character; questions.3.question: String should have at least 1 character; questions.4.question: String should have at least 1 character",
        ),
        (
            r#"{"questions": []"#,
            "Expecting ',' delimiter: line 1 column 17 (char 16)",
        ),
        (
            r#"{"a""#,
            "Expecting ':' delimiter: line 1 column 5 (char 4)",
        ),
        (
            "[1,]",
            "Illegal trailing comma before end of array: line 1 column 3 (char 2)",
        ),
    ];
    for (bad, expected) in question_cases {
        let mut model = Model::new(vec![json!(bad), q(&[])]);
        questions(&mut model, "p", &talk).await.unwrap();
        assert_eq!(retry_reason(&model), expected, "{bad:?}");
    }
    let outline_cases = [
        (
            r#"{"objective":"x","extra":1}"#,
            "extra: Extra inputs are not permitted",
        ),
        (
            r#"{"objective":[]}"#,
            "objective: Input should be a valid string",
        ),
        (
            r#"{"objective":"x","checks":[1]}"#,
            "checks.0: Input should be a valid string",
        ),
        (
            r#"{"objective":"","permitted_paths":["../x"]}"#,
            "objective: String should have at least 1 character; permitted_paths.0: Value error, must be a relative path inside the repository: '../x'",
        ),
        (
            r#"{"objective":"x","extra":1,"checks":[1,2]}"#,
            "checks.0: Input should be a valid string; checks.1: Input should be a valid string; extra: Extra inputs are not permitted",
        ),
    ];
    for (bad, expected) in outline_cases {
        let mut model = Model::new(vec![json!(bad), form()]);
        write(&mut model, "p", &talk).await.unwrap();
        assert_eq!(retry_reason(&model), expected, "{bad:?}");
    }
}

#[tokio::test]
async fn test_an_error_of_ask_passes_through_unchanged() {
    #[derive(Debug, PartialEq, Eq)]
    struct Marker;

    impl fmt::Display for Marker {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("the model is gone")
        }
    }

    struct Failing {
        calls: usize,
    }

    #[async_trait(?Send)]
    impl Ask for Failing {
        type Error = Marker;

        async fn ask(&mut self, _: &str, _: &Value) -> Result<String, Marker> {
            self.calls += 1;
            Err(Marker)
        }
    }

    let mut failing = Failing { calls: 0 };
    let talk = Talk {
        wish: "w".to_string(),
        ..Default::default()
    };
    let result = questions(&mut failing, "p", &talk).await;
    assert!(matches!(result, Err(FormError::Ask(Marker))));
    assert_eq!(failing.calls, 1);
}

#[tokio::test]
async fn test_the_outline() {
    let mut model = Model::new(vec![merge(
        form(),
        json!({
            "permitted_paths": [],
            "checks": ["", "make test", " "],
            "acceptance_criteria": [""],
        }),
    )]);
    let talk = Talk {
        wish: "w".to_string(),
        remarks: vec!["not so big".to_string(), "in Rust".to_string()],
        ..Default::default()
    };
    let found = write(&mut model, "p", &talk).await.unwrap();
    assert_eq!(found.permitted_paths, vec!["**"]);
    assert_eq!(found.checks, vec!["make test"]);
    assert!(found.acceptance_criteria.is_empty());
    assert!(model.prompts[0].starts_with(WRITING));
    assert_eq!(model.schemas, vec![(*OUTLINE).clone()]);
    assert!(
        model.prompts[0].contains("The person said about your last text:\n- not so big\n- in Rust")
    );

    let mut model = Model::new(vec![
        merge(form(), json!({"permitted_paths": ["../x"]})),
        form(),
    ]);
    assert_eq!(
        write(&mut model, "p", &talk).await.unwrap().permitted_paths,
        vec!["src/**"]
    );
    assert!(model.prompts[1].ends_with(
        "\n\nYour last answer could not be used: permitted_paths.0: Value error, must be a relative path inside the repository: '../x'"
    ));

    let mut model = Model::new(vec![merge(form(), json!({"objective": ""})), json!("no")]);
    let result = write(&mut model, "p", &talk).await;
    assert!(matches!(result, Err(FormError::Outline(_))));
}

#[test]
fn test_the_outline_becomes_a_contract() {
    let outline: Outline = parse(form()).unwrap();
    let fields = contract_fields(&outline);
    assert!(fields.is_object());
    let contract: TaskContract = parse(fields).unwrap();
    assert_eq!(contract.objective, "Add a cache");
    assert_eq!(contract.specification, "At most 10.");
    assert_eq!(contract.permitted_paths, vec!["src/**"]);
    assert_eq!(
        contract
            .validation
            .iter()
            .map(|command| command.run.as_str())
            .collect::<Vec<_>>(),
        vec!["make test"]
    );
    assert_eq!(contract.acceptance_criteria, vec!["It is faster."]);
}

#[tokio::test]
async fn test_the_whole_talk() {
    let mut model = Model::new(vec![
        q(&["How big?", "Where?"]),
        q(&["How old?"]),
        q(&[]),
        form(),
        merge(form(), json!({"objective": "Add a small cache"})),
    ]);
    let mut lea = Lea::new(vec!["ten", "", "a day", "smaller", ""]);
    let found = hold(&mut lea, &mut model, "p", "a cache")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.objective, "Add a small cache");
    assert_eq!(
        lea.seen
            .iter()
            .map(|outline| outline.objective.as_str())
            .collect::<Vec<_>>(),
        vec!["Add a cache", found.objective.as_str()]
    );
    assert_eq!(
        lea.asked[..3],
        [
            ("How big?".to_string(), "How big? yes".to_string()),
            ("Where?".to_string(), "Where? yes".to_string()),
            ("How old?".to_string(), "How old? yes".to_string()),
        ]
    );
    assert!(lea.asked[3].0.starts_with("Enter starts the work"));
    assert_eq!(lea.asked[3], lea.asked[4]);
    assert!(
        model.prompts[3].contains("- How big?\n  ten\n- Where?\n  Where? yes\n- How old?\n  a day")
    );
    assert!(model.prompts[4].contains("- smaller"));
    assert!(!model.prompts[3].contains("- smaller"));
    assert_eq!(
        lea.said,
        vec!["A few questions, then I work alone. Enter accepts the suggestion."]
    );
}

#[tokio::test]
async fn test_the_person_can_end_the_questions_or_everything() {
    let mut lea = Lea::new(vec!["GO", "Stop"]);
    let mut model = Model::new(vec![q(&["How big?", "Where?"]), form()]);
    assert_eq!(hold(&mut lea, &mut model, "p", "w").await.unwrap(), None);
    assert_eq!(lea.asked.len(), 2);

    let mut lea = Lea::new(vec![""]);
    let mut model = Model::new(vec![q(&[]), form()]);
    assert_eq!(
        hold(&mut lea, &mut model, "p", "w")
            .await
            .unwrap()
            .unwrap()
            .objective,
        "Add a cache"
    );
    assert!(lea.said.is_empty());
}

#[tokio::test]
async fn test_there_are_not_more_than_two_rounds_and_no_empty_answers() {
    let mut model = Model::new(vec![
        json!({"questions": [{"question": "0?", "suggestion": ""}]}),
        json!({"questions": [{"question": "1?", "suggestion": ""}]}),
        form(),
    ]);
    let mut lea = Lea::new(vec!["", "", "", ""]);
    assert!(
        hold(&mut lea, &mut model, "p", "w")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        !model
            .prompts
            .last()
            .unwrap()
            .contains("Questions and answers")
    );
    assert_eq!(model.prompts.len(), 3);
}
