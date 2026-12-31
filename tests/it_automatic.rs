mod common;

use std::collections::HashSet;
use std::future::Future;
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use ai_council::models::{
    DataPolicy, Outcome, Role, TaskKind, TaskState as S, TurnResult, Usage,
};
use ai_council::orchestrator::store::TaskFields;
use ai_council::workspace::Workspaces;
use common::base;
use common::fake_office::{
    behave, settings, settle, shipped, source, start, write, Answer, Behave, FakeTurn,
    StartOptions, TestOffice,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::task::LocalSet;

static OFFICE_SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static OFFICE_PERSON: OnceLock<TempDir> = OnceLock::new();

async fn office_serial() -> tokio::sync::MutexGuard<'static, ()> {
    OFFICE_SERIAL.lock().await
}

fn office_person() {
    OFFICE_PERSON.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        // SAFETY: all git-using tests in this binary hold OFFICE_SERIAL.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
        }
        folder
    });
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn skip_sandbox(name: &str) -> bool {
    if base::sandbox_available() {
        return true;
    }
    let missing = base::missing_tools();
    if missing.is_empty() {
        println!("skipped: no user session");
    } else {
        println!("skipped: not installed: {}", missing.join(", "));
    }
    let _ = name;
    false
}

fn automatic() -> StartOptions {
    StartOptions::new().mode("automatic")
}

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn answer_behave<F>(function: F) -> Behave
where
    F: Fn(&FakeTurn, &Rc<TestOffice>) -> Answer + 'static,
{
    behave(move |turn, office| {
        let reply = function(&turn, &office);
        async move { Ok(reply) }
    })
}

fn form(answer: Value) -> Answer {
    TurnResult {
        outcome: Outcome::Ok,
        text: serde_json::to_string(&answer).expect("form JSON"),
        structured: Some(answer),
        session_id: None,
        usage: Usage::default(),
        detail: String::new(),
        retry_at: None,
    }
    .into()
}

fn text_result(text: &str) -> TurnResult {
    TurnResult {
        outcome: Outcome::Ok,
        text: text.to_string(),
        structured: None,
        session_id: None,
        usage: Usage::default(),
        detail: String::new(),
        retry_at: None,
    }
}

#[derive(Clone)]
enum Reply {
    Value(Value),
    Result(TurnResult),
}

impl Reply {
    fn into_answer(self) -> Answer {
        match self {
            Reply::Value(value) => form(value),
            Reply::Result(result) => result.into(),
        }
    }
}

#[derive(Clone)]
enum Handler {
    Reply(Reply),
    Func(Rc<dyn Fn(&FakeTurn, &Rc<TestOffice>) -> Reply>),
}

impl Handler {
    fn reply(&self, turn: &FakeTurn, office: &Rc<TestOffice>) -> Reply {
        match self {
            Handler::Reply(reply) => reply.clone(),
            Handler::Func(function) => function(turn, office),
        }
    }
}

fn value_reply(value: Value) -> Handler {
    Handler::Reply(Reply::Value(value))
}

fn func_reply<F>(function: F) -> Handler
where
    F: Fn(&FakeTurn, &Rc<TestOffice>) -> Reply + 'static,
{
    Handler::Func(Rc::new(function))
}

fn office_of<J>(junior: J, senior: Vec<(TaskKind, Handler)>) -> Behave
where
    J: Fn(&FakeTurn, &Rc<TestOffice>) -> Answer + 'static,
{
    answer_behave(move |turn, office| {
        if let Some((_, handler)) = senior
            .iter()
            .find(|(kind, _)| *kind == turn.task.contract.kind)
        {
            return handler.reply(turn, office).into_answer();
        }
        junior(turn, office)
    })
}

fn advice(needs_person: bool) -> Value {
    json!({"advice": "look again", "needs_person": needs_person})
}

fn approve() -> Value {
    json!({"verdict": "approve", "findings": []})
}

fn changes() -> Value {
    json!({
        "verdict": "changes",
        "findings": [{"file": "a.py", "line": 1, "problem": "it may rain"}],
    })
}

fn right() -> Value {
    json!({"run": "grep -q right a.py"})
}

fn planner() -> Value {
    json!({"kind": "plan", "role": "chief_architect"})
}

fn planned(key: &str) -> Value {
    json!({
        "key": key,
        "objective": format!("build {key}"),
        "specification": "",
        "kind": "implement",
        "change": "feat",
        "permitted_paths": [format!("{key}.py")],
        "checks": [],
        "acceptance_criteria": [],
        "risk": "low",
        "depends_on": [],
    })
}

fn planned_fields(key: &str, fields: Value) -> Value {
    let mut base = planned(key);
    if let Value::Object(extra) = fields {
        base.as_object_mut().unwrap().extend(extra);
    }
    base
}

fn rescue(files: &[(&str, &str)], edits: &[(&str, &str, &str)], checks: &[&str]) -> Value {
    json!({
        "explanation": "The cache was wrong.",
        "files": files
            .iter()
            .map(|(path, content)| json!({"path": path, "content": content}))
            .collect::<Vec<_>>(),
        "edits": edits
            .iter()
            .map(|(path, old, new)| json!({"path": path, "old": old, "new": new}))
            .collect::<Vec<_>>(),
        "checks": checks,
    })
}

fn asked(office: &TestOffice, kind: TaskKind) -> Vec<String> {
    let mut found = Vec::new();
    for provider in ["fhnw", "claude", "codex"] {
        let Some(fake) = office.fakes.get(provider) else {
            continue;
        };
        for turn in fake.turns().iter() {
            if turn.task.contract.kind == kind {
                found.push(turn.agent.id.clone());
            }
        }
    }
    found
}

fn said(office: &TestOffice, kind: &str) -> Vec<String> {
    office
        .db
        .all(
            "SELECT data FROM events WHERE kind = ? ORDER BY seq",
            &[&kind],
        )
        .unwrap()
        .into_iter()
        .map(|row| {
            let data: String = row.get("data");
            let value: Value = serde_json::from_str(&data).unwrap();
            value["text"].as_str().expect("event text").to_string()
        })
        .collect()
}

#[tokio::test]
async fn test_a_senior_writes_what_a_junior_cannot() {
    if !skip_sandbox("test_a_senior_writes_what_a_junior_cannot") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        for person in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            let script = office_of(
                |turn, _office| {
                    let name = format!("{}.py", turn.task.contract.objective);
                    write(turn, &name, "wrong\nx\n");
                    Answer::from("")
                },
                vec![
                    (TaskKind::Advice, value_reply(advice(person))),
                    (
                        TaskKind::Rescue,
                        value_reply(rescue(&[], &[("a.py", "wrong", "right")], &[])),
                    ),
                ],
            );
            let office = start(
                &config,
                &src,
                script,
                automatic()
                    .github(true)
                    .task("a", json!({"validation": [right()], "risk": "low"}))
                    .task("b", json!(["a"])),
            )
            .await;
            let ended = settle(&office).await;
            let states: HashSet<S> = ended.values().map(|task| task.state).collect();
            let expected: HashSet<S> = [S::Completed].into_iter().collect();
            assert_eq!(states, expected, "person={person}");
            assert_eq!(
                office.integration("a.py").as_deref(),
                Some("right\nx\n"),
                "person={person}"
            );
            assert_eq!(
                (
                    asked(&office, TaskKind::Advice).len(),
                    asked(&office, TaskKind::Rescue).len()
                ),
                (1, 1),
                "person={person}"
            );
            assert_ne!(
                asked(&office, TaskKind::Advice),
                asked(&office, TaskKind::Rescue),
                "a second opinion comes from somebody else"
            );
            assert!(said(&office, "task.rescued")[0]
                .contains("wrote the change itself: The cache was wrong."));
            let branch = Workspaces::branch(&office.job.id, None);
            let repo = office.workspaces.repo(&office.job.id);
            let names = base::git(&repo, &["log", "--format=%an", &branch, "--", "a.py"]);
            let rescuers = asked(&office, TaskKind::Rescue);
            assert!(
                names.to_lowercase().contains(&rescuers[0]),
                "{names} does not name {}",
                rescuers[0]
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_an_answer_comes_too_late_if_a_person_has_decided() {
    if !skip_sandbox("test_an_answer_comes_too_late_if_a_person_has_decided") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = office_of(
            |turn, _office| {
                let text = if turn.task.reason.contains("a person") {
                    "right at last\n"
                } else {
                    "wrong\n"
                };
                write(turn, "a.py", text);
                Answer::from("")
            },
            vec![
                (TaskKind::Advice, value_reply(advice(true))),
                (
                    TaskKind::Rescue,
                    func_reply(|turn, office| {
                        let parent = turn.task.parent_id.clone().expect("parent id");
                        office
                            .store
                            .start_over(
                                &parent,
                                "tried again by a person",
                                TaskFields::default(),
                            )
                            .unwrap();
                        Reply::Value(rescue(
                            &[("a.py", "right, but too late\n")],
                            &[],
                            &[],
                        ))
                    }),
                ),
            ],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic().task("a", json!({"validation": [right()]})),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!(a.state, S::Completed);
        assert_eq!(
            office.integration("a.py").as_deref(),
            Some("right at last\n")
        );
        let rescue_states: Vec<S> = office
            .store
            .tasks(Some(&office.job.id), &[])
            .unwrap()
            .into_iter()
            .filter(|task| task.contract.kind == TaskKind::Rescue)
            .map(|task| task.state)
            .collect();
        assert_eq!(rescue_states, vec![S::Completed]);
        assert!(said(&office, "task.rescued").is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_an_answer_that_does_not_fit_is_corrected() {
    if !skip_sandbox("test_an_answer_that_does_not_fit_is_corrected") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = office_of(
            |turn, _office| {
                write(turn, "a.py", "x\n");
                Answer::from("")
            },
            vec![
                (TaskKind::Advice, value_reply(advice(false))),
                (
                    TaskKind::Rescue,
                    func_reply(|turn, _office| {
                        if !turn.prompt.contains("could not be used") {
                            return Reply::Value(rescue(
                                &[],
                                &[("a.py", "missing", "right")],
                                &[],
                            ));
                        }
                        assert!(turn.prompt.contains("it has to be there exactly once"));
                        Reply::Value(rescue(&[("a.py", "right\n")], &[], &[]))
                    }),
                ),
            ],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic().task("a", json!({"validation": [right()]})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::Completed);
        assert_eq!(office.integration("a.py").as_deref(), Some("right\n"));
        assert_eq!(asked(&office, TaskKind::Rescue).len(), 2);
    })
    .await;
}

#[tokio::test]
async fn test_only_after_two_seniors_a_person_is_needed_and_the_rest_goes_on() {
    if !skip_sandbox("test_only_after_two_seniors_a_person_is_needed_and_the_rest_goes_on") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = office_of(
            |turn, _office| {
                let name = format!("{}.py", turn.task.contract.objective);
                write(turn, &name, "x\n");
                Answer::from("")
            },
            vec![
                (TaskKind::Advice, value_reply(advice(false))),
                (
                    TaskKind::Rescue,
                    value_reply(rescue(&[("a.py", "still wrong\n")], &[], &[])),
                ),
            ],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic()
                .task("a", json!({"validation": [right()]}))
                .task("b", json!([]))
                .task("c", json!(["a"])),
        )
        .await;
        let ended = settle(&office).await;
        let states: Vec<S> = list(&["a", "b", "c"])
            .iter()
            .map(|key| ended[key].state)
            .collect();
        assert_eq!(
            states,
            vec![S::NeedsHelp, S::Completed, S::WaitingDependency]
        );
        let mut rescuers = asked(&office, TaskKind::Rescue);
        rescuers.sort();
        assert_eq!(rescuers, list(&["claude", "codex"]));
        let for_person: Vec<String> = office
            .store
            .for_person(None)
            .unwrap()
            .into_iter()
            .map(|task| task.id)
            .collect();
        assert_eq!(for_person, vec![office.ids["a"].clone()]);
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_may_correct_a_check_of_the_plan_but_not_of_the_person() {
    if !skip_sandbox("test_a_senior_may_correct_a_check_of_the_plan_but_not_of_the_person") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        for mine in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            let plan = json!({
                "summary": "",
                "decisions": [],
                "tasks": [planned_fields("a", json!({"checks": ["test -f typo.py"]}))],
            });
            let right_value = right();
            let right_run = right_value["run"].as_str().unwrap();
            let answer = rescue(&[("a.py", "right\n")], &[], &[right_run]);
            let script = office_of(
                |turn, _office| {
                    write(turn, "a.py", "x\n");
                    Answer::from("")
                },
                vec![
                    (TaskKind::Plan, value_reply(plan)),
                    (TaskKind::Advice, value_reply(advice(false))),
                    (TaskKind::Rescue, value_reply(answer)),
                ],
            );
            let options = if mine {
                automatic().task("a", json!({"validation": [{"run": "test -f typo.py"}]}))
            } else {
                automatic().task("plan", planner())
            };
            let office = start(&config, &src, script, options).await;
            settle(&office).await;
            let writing: Vec<_> = office
                .store
                .tasks(None, &[])
                .unwrap()
                .into_iter()
                .filter(|task| task.contract.writes())
                .collect();
            assert_eq!(writing.len(), 1);
            let task = &writing[0];
            assert_eq!(
                task.state,
                if mine { S::NeedsHelp } else { S::Completed },
                "mine={mine}"
            );
            let runs: Vec<String> = task
                .contract
                .validation
                .iter()
                .map(|command| command.run.clone())
                .collect();
            assert_eq!(
                runs,
                if mine {
                    list(&["test -f typo.py"])
                } else {
                    list(&[right_run])
                },
                "mine={mine}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_colleague_starts_over_if_no_senior_may_help() {
    if !skip_sandbox("test_a_colleague_starts_over_if_no_senior_may_help") {
        return;
    }
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = answer_behave(|turn, _office| {
            write(
                turn,
                "a.py",
                if turn.agent.id != "ada" {
                    "right\n"
                } else {
                    "wrong\n"
                },
            );
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            script,
            automatic()
                .policy(DataPolicy::LocalOnly)
                .task("a", json!({"validation": [right()]})),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!((a.state, a.agent_id.as_deref()), (S::Completed, Some("ben")));
        assert!(said(&office, "task.restarted")[0].contains("a colleague starts over"));
        assert!(office.fakes["claude"].turns().is_empty());
        assert!(office.fakes["codex"].turns().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_it_does_not_start_over_forever() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = answer_behave(|turn, _office| {
            write(turn, "AGENTS.md", "no\n");
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            script,
            automatic()
                .policy(DataPolicy::LocalOnly)
                .task("a", json!([])),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::NeedsHelp);
        assert_eq!(said(&office, "task.restarted").len(), 2);
        let agents: HashSet<String> = office
            .fake
            .turns()
            .iter()
            .map(|turn| turn.agent.id.clone())
            .collect();
        assert_eq!(
            agents,
            list(&["ada", "ben"]).into_iter().collect::<HashSet<_>>()
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_plan_is_tried_again_by_somebody_else() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        config.agents.insert(
            "emil".to_string(),
            base::agent_for("emil", Role::SeniorEngineer, "codex"),
        );
        let plan = json!({
            "summary": "",
            "decisions": [],
            "tasks": [planned("a")],
        });
        let script = answer_behave(move |turn, _office| {
            if turn.task.contract.kind == TaskKind::Plan {
                if turn.agent.id == "emil" {
                    return form(plan.clone());
                }
                return form(json!({"summary": ""}));
            }
            write(turn, "a.py", "x\n");
            Answer::from("")
        });
        let office = start(
            &config,
            &src,
            script,
            automatic().task("plan", planner()),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("plan").unwrap().state, S::Completed);
        assert_eq!(asked(&office, TaskKind::Plan), list(&["claude", "emil"]));
    })
    .await;
}

#[tokio::test]
async fn test_without_a_plan_the_objective_is_one_task() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for policy in [DataPolicy::ExternalAllowed, DataPolicy::LocalOnly] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            config
                .agents
                .insert("otto".to_string(), base::agent("otto", Role::JuniorExplorer));
            let script = office_of(
                |turn, _office| {
                    write(turn, "a.py", "x\n");
                    Answer::from("")
                },
                vec![(
                    TaskKind::Plan,
                    value_reply(json!({"summary": "I do not know."})),
                )],
            );
            let mut planner_contract = planner();
            planner_contract["permitted_paths"] = json!(["*.py"]);
            let office = start(
                &config,
                &src,
                script,
                automatic()
                    .policy(policy)
                    .task("plan", planner_contract),
            )
            .await;
            let ended = settle(&office).await;
            let plan = ended.get("plan").unwrap();
            assert_eq!(
                (
                    plan.state,
                    plan.contract.kind,
                    plan.contract.permitted_paths.clone()
                ),
                (S::Completed, TaskKind::Implement, list(&["*.py"])),
                "policy={policy}"
            );
            let endings: Vec<String> = said(&office, "task.restarted")
                .into_iter()
                .map(|text| text.rsplit("; ").next().unwrap().to_string())
                .collect();
            assert_eq!(
                endings,
                list(&[
                    "a colleague starts over",
                    "there is no plan, so it is done as one task"
                ]),
                "policy={policy}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_an_objective_that_became_a_task_gets_as_many_colleagues_as_any_other() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        config
            .agents
            .insert("otto".to_string(), base::agent("otto", Role::JuniorExplorer));
        let script = office_of(
            |turn, _office| {
                write(turn, "AGENTS.md", "no\n");
                Answer::from("")
            },
            vec![(
                TaskKind::Plan,
                value_reply(json!({"summary": "I do not know."})),
            )],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic()
                .policy(DataPolicy::LocalOnly)
                .task("plan", planner()),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("plan").unwrap().state, S::NeedsHelp);
        assert_eq!(said(&office, "task.restarted").len(), 2 + 2);
    })
    .await;
}

#[tokio::test]
async fn test_a_peer_cannot_send_a_change_back_forever() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let cases = vec![
            (DataPolicy::ExternalAllowed, Reply::Value(approve()), 1usize, true),
            (DataPolicy::LocalOnly, Reply::Value(approve()), 0usize, true),
            (
                DataPolicy::ExternalAllowed,
                Reply::Result(text_result("Hm.")),
                2usize,
                true,
            ),
        ];
        for (policy, senior, seniors, _merged) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            let senior_is_approve = matches!(&senior, Reply::Value(value) if *value == approve());
            let expects_remarks = !senior_is_approve || seniors == 0;
            let senior_reply = senior.clone();
            let script = office_of(
                |turn, _office| {
                    let length = turn.prompt.chars().count();
                    write(turn, "a.py", &format!("{length}\n"));
                    Answer::from("")
                },
                vec![(
                    TaskKind::Review,
                    func_reply(move |turn, _office| {
                        if turn.agent.provider != "fhnw" {
                            senior_reply.clone()
                        } else {
                            Reply::Value(changes())
                        }
                    }),
                )],
            );
            let office = start(
                &config,
                &src,
                script,
                automatic()
                    .policy(policy)
                    .task("a", json!({"risk": "medium"})),
            )
            .await;
            let ended = settle(&office).await;
            let a = ended.get("a").unwrap();
            let by = asked(&office, TaskKind::Review);
            assert_eq!(a.state, S::Completed, "policy={policy} seniors={seniors}");
            assert_eq!(
                by.iter().filter(|name| name.as_str() == "iris").count(),
                2,
                "policy={policy} seniors={seniors}"
            );
            assert_eq!(
                by.len(),
                2 + seniors,
                "policy={policy} seniors={seniors}"
            );
            let notes = said(&office, "task.remarks");
            let remarks_match = notes.iter().map(|note| note.contains("it may rain")).collect::<Vec<_>>()
                == vec![true];
            assert_eq!(
                remarks_match,
                expects_remarks,
                "policy={policy} seniors={seniors} notes={notes:?}"
            );
            if seniors > 0 {
                let codex = office.fakes.get("codex").unwrap();
                let turn = {
                    let turns = codex.turns();
                    turns
                        .iter()
                        .find(|turn| turn.task.contract.kind == TaskKind::Review)
                        .cloned()
                        .expect("review turn by codex")
                };
                assert!(
                    turn.prompt
                        .contains("A junior reviewer asks for changes again:\n- a.py:1: it may rain"),
                    "{}",
                    turn.prompt
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_can_agree_with_the_peer() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = office_of(
            |turn, _office| {
                if turn.prompt.contains("codex reviewed your change") {
                    write(turn, "a.py", "good\n");
                } else {
                    let length = turn.prompt.chars().count();
                    write(turn, "a.py", &format!("{length}\n"));
                }
                Answer::from("")
            },
            vec![(
                TaskKind::Review,
                func_reply(|turn, _office| {
                    if turn.prompt.contains("good") {
                        Reply::Value(approve())
                    } else {
                        Reply::Value(changes())
                    }
                }),
            )],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic().task("a", json!({"risk": "medium"})),
        )
        .await;
        let ended = settle(&office).await;
        let a = ended.get("a").unwrap();
        assert_eq!(a.state, S::Completed);
        assert_eq!(office.integration("a.py").as_deref(), Some("good\n"));
        assert!(said(&office, "task.remarks").is_empty());
        assert_eq!(
            asked(&office, TaskKind::Review),
            list(&["iris", "iris", "iris", "codex"])
        );
    })
    .await;
}

#[tokio::test]
async fn test_risky_work_of_a_private_project_does_not_wait() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        for peers in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let mut config = settings();
            shipped(&mut config);
            if !peers {
                config.agents.remove("iris");
            }
            let script = office_of(
                |turn, _office| {
                    write(turn, "a.py", "x\n");
                    Answer::from("")
                },
                vec![(TaskKind::Review, value_reply(approve()))],
            );
            let office = start(
                &config,
                &src,
                script,
                automatic()
                    .policy(DataPolicy::LocalOnly)
                    .task("a", json!({"risk": "high"})),
            )
            .await;
            let ended = settle(&office).await;
            assert_eq!(ended.get("a").unwrap().state, S::Completed);
            assert_eq!(
                asked(&office, TaskKind::Review),
                if peers { list(&["iris"]) } else { vec![] },
                "peers={peers}"
            );
            let notes = said(&office, "task.unreviewed");
            assert_eq!(notes.len(), 1);
            let note = &notes[0];
            assert!(
                note.contains(if peers {
                    "a junior reviewed it"
                } else {
                    "without a review"
                }),
                "{note}"
            );
            assert!(note.contains("no reviewer is available"), "{note}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_change_that_is_too_big_to_be_shown_is_reviewed_by_a_peer() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = office_of(
            |turn, _office| {
                write(turn, "a.py", &"x = 1\n".repeat(20_000));
                Answer::from("")
            },
            vec![(TaskKind::Review, value_reply(approve()))],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic().task("a", json!({"risk": "high"})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::Completed);
        assert_eq!(asked(&office, TaskKind::Review), list(&["iris"]));
        assert!(said(&office, "task.unreviewed")[0].contains("cannot be shown everything"));
    })
    .await;
}

#[tokio::test]
async fn test_a_review_that_fails_is_done_by_the_next_best() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = office_of(
            |turn, _office| {
                write(turn, "a.py", "x\n");
                Answer::from("")
            },
            vec![(
                TaskKind::Review,
                Handler::Reply(Reply::Result(text_result("Hm."))),
            )],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic().task("a", json!({"risk": "high"})),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::Completed);
        let mut by = asked(&office, TaskKind::Review);
        by.sort();
        assert_eq!(by, list(&["claude", "codex", "iris", "iris"]));
        let notes: Vec<bool> = said(&office, "task.unreviewed")
            .iter()
            .map(|note| note.contains("a junior reviewed it"))
            .collect();
        assert_eq!(notes, vec![true, false]);
        assert!(office.store.for_person(None).unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_nobody_reviews_what_the_same_model_wrote() {
    let _guard = office_serial().await;
    office_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let mut config = settings();
        shipped(&mut config);
        let script = office_of(
            |turn, _office| {
                if turn.task.contract.kind == TaskKind::Implement {
                    write(turn, "AGENTS.md", "no\n");
                }
                Answer::from("")
            },
            vec![
                (TaskKind::Advice, value_reply(advice(false))),
                (
                    TaskKind::Rescue,
                    value_reply(rescue(
                        &[("AGENTS.md", "rules\n"), ("a.py", "x\n")],
                        &[],
                        &[],
                    )),
                ),
                (TaskKind::Review, value_reply(approve())),
            ],
        );
        let office = start(
            &config,
            &src,
            script,
            automatic().task(
                "a",
                json!({"risk": "high", "permitted_paths": ["**"]}),
            ),
        )
        .await;
        let ended = settle(&office).await;
        assert_eq!(ended.get("a").unwrap().state, S::Completed);
        let rescuers: HashSet<String> = asked(&office, TaskKind::Rescue).into_iter().collect();
        let reviewers: HashSet<String> = asked(&office, TaskKind::Review).into_iter().collect();
        assert!(rescuers.is_disjoint(&reviewers));
    })
    .await;
}
