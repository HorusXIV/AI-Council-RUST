//! The benchmark with agents that do what a test says; the hidden tests really run in the sandbox.

mod common;

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use ai_council::adapters::base::{Adapter, Turn};
use ai_council::benchmark::results::read;
use ai_council::benchmark::runner::{
    Benchmark, BenchmarkOptions, Interrupted, Setup, judge, own_python, SETUPS,
};
use ai_council::benchmark::tasks::{BenchTask, load};
use ai_council::config::Settings;
use ai_council::models::{Gauge, Outcome, Role, TaskKind, TurnResult, Usage};
use ai_council::orchestrator::office::{AdapterFactory, AdapterMap, Orchestrator};
use async_trait::async_trait;
use common::base;
use common::fake_office::{self, Answer, FakeTurn, TestSettings, write};
use futures_util::future::LocalBoxFuture;

const HIDDEN: &str = r#"from shop import price

def test_price():
    assert price(3) == 6
"#;

const ABOUT: &str = r#"title = "Prices"
kind = "feature"
difficulty = "easy"
objective = "Add price"
specification = "price(n) is twice n"
paths = ["shop/**"]
check = "python -m pytest -q"
"#;

fn skip(reason: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
}

fn pytest_available() -> bool {
    for program in ["python", "python3"] {
        let works = Command::new(program)
            .args(["-m", "pytest", "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if works {
            return true;
        }
    }
    false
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
    if !pytest_available() {
        skip("pytest");
        return false;
    }
    true
}

fn make_task(parent: &Path) -> BenchTask {
    let folder = parent.join("tasks").join("prices");
    let files = [
        ("task.toml", ABOUT),
        ("repo/shop/__init__.py", ""),
        (
            "repo/tests/test_shop.py",
            "import shop\n\ndef test_import():\n    assert shop.price(0) == 0\n",
        ),
        ("hidden/test_price.py", HIDDEN),
    ];
    for (name, text) in files {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let found = load(&parent.join("tasks"), None).unwrap();
    found.into_iter().next().expect("one task")
}

type Behavior = Rc<dyn Fn(FakeTurn) -> LocalBoxFuture<'static, Result<Answer, String>>>;

fn behave<F, Fut>(function: F) -> Behavior
where
    F: Fn(FakeTurn) -> Fut + 'static,
    Fut: std::future::Future<Output = Result<Answer, String>> + 'static,
{
    Rc::new(move |turn| Box::pin(function(turn)))
}

fn behave_sync<F>(function: F) -> Behavior
where
    F: Fn(FakeTurn) -> Result<Answer, String> + 'static,
{
    Rc::new(move |turn| Box::pin(ready(function(turn))))
}

struct BenchFake {
    behave: Behavior,
    written: bool,
    turns: RefCell<Vec<FakeTurn>>,
}

impl BenchFake {
    fn new(behave: Behavior, written: bool) -> Rc<Self> {
        Rc::new(Self {
            behave,
            written,
            turns: RefCell::new(Vec::new()),
        })
    }

    fn turns(&self) -> std::cell::Ref<'_, Vec<FakeTurn>> {
        self.turns.borrow()
    }
}

#[async_trait(?Send)]
impl Adapter for BenchFake {
    fn written(&self) -> bool {
        self.written
    }

    async fn run(&self, turn: Turn) -> TurnResult {
        let recorded = FakeTurn::from(&turn);
        self.turns.borrow_mut().push(recorded.clone());
        let cancel = turn.cancel.clone();
        let future = (self.behave)(recorded);
        let result = tokio::select! {
            _ = cancel.cancelled() => None,
            result = future => Some(result),
        };
        let Some(result) = result else {
            return TurnResult {
                outcome: Outcome::Cancelled,
                text: String::new(),
                structured: None,
                session_id: None,
                usage: Usage::default(),
                detail: String::new(),
                retry_at: None,
            };
        };
        match result {
            Err(error) => panic!("{error}"),
            Ok(Answer::Result(result)) => result,
            Ok(Answer::Text(text)) => TurnResult {
                outcome: Outcome::Ok,
                text,
                structured: None,
                session_id: Some(format!("s-{}-{}", turn.agent.id, turn.task.id)),
                usage: Usage::default(),
                detail: String::new(),
                retry_at: None,
            },
        }
    }

    async fn problems(&self) -> Vec<String> {
        Vec::new()
    }

    fn capacity(&self) -> usize {
        4
    }

    fn gauge(&self) -> Option<Gauge> {
        None
    }

    async fn aclose(&self) {}
}

struct Fakes {
    fhnw: Rc<BenchFake>,
    claude: Rc<BenchFake>,
    codex: Rc<BenchFake>,
}

impl Fakes {
    fn new(behave: Behavior) -> Rc<Self> {
        Rc::new(Self {
            fhnw: BenchFake::new(Rc::clone(&behave), false),
            claude: BenchFake::new(Rc::clone(&behave), true),
            codex: BenchFake::new(behave, true),
        })
    }

    fn factory(self: &Rc<Self>) -> AdapterFactory {
        let fakes = Rc::clone(self);
        Rc::new(move |office: &Orchestrator| {
            let mut adapters = AdapterMap::new();
            for name in ["fhnw", "claude", "codex"] {
                if !office.settings.providers.contains_key(name) {
                    continue;
                }
                let fake: Rc<BenchFake> = match name {
                    "fhnw" => Rc::clone(&fakes.fhnw),
                    "claude" => Rc::clone(&fakes.claude),
                    "codex" => Rc::clone(&fakes.codex),
                    _ => unreachable!(),
                };
                adapters.insert(name.to_string(), fake as Rc<dyn Adapter>);
            }
            adapters
        })
    }
}

struct Made {
    benchmark: Benchmark,
    fakes: Rc<Fakes>,
    said: Rc<RefCell<Vec<String>>>,
}

fn bench_with(
    settings: &TestSettings,
    tmp: &Path,
    behave: Behavior,
    setups: &[&str],
    options: impl FnOnce(&mut BenchmarkOptions),
) -> Made {
    let fakes = Fakes::new(behave);
    let said = Rc::new(RefCell::new(Vec::<String>::new()));
    let spoken = Rc::clone(&said);
    let say: ai_council::benchmark::runner::Say =
        Rc::new(move |text: &str| spoken.borrow_mut().push(text.to_string()));
    let chosen: Vec<Setup> = setups
        .iter()
        .map(|name| SETUPS.get(name).expect("known setup").clone())
        .collect();
    let mut settings_options = BenchmarkOptions {
        make_adapters: fakes.factory(),
        ..Default::default()
    };
    options(&mut settings_options);
    let mut benchmark = Benchmark::new(
        &settings.settings,
        chosen,
        tmp.join("out").join("results.jsonl"),
        say,
        settings_options,
    );
    benchmark.look_every = 0.05;
    Made {
        benchmark,
        fakes,
        said,
    }
}

fn bench(settings: &TestSettings, tmp: &Path, behave: Behavior, setups: &[&str]) -> Made {
    bench_with(settings, tmp, behave, setups, |_| {})
}

fn solve(turn: &FakeTurn, text: &str) -> Answer {
    if turn.task.contract.kind == TaskKind::Review {
        return Answer::Text(r#"{"verdict": "approve", "findings": []}"#.to_string());
    }
    write(turn, "shop/__init__.py", text);
    Answer::Text("done".to_string())
}

fn solve_default(turn: &FakeTurn) -> Answer {
    solve(turn, "def price(n):\n    return 2 * n\n")
}

#[tokio::test]
async fn test_premium_agents_only_when_they_are_asked_for() {
    let settings = fake_office::settings();
    let tmp = tempfile::tempdir().unwrap();
    let without = bench(
        &settings,
        tmp.path(),
        behave_sync(|turn| Ok(solve_default(&turn))),
        &["junior", "office"],
    );
    let planned = bench(
        &settings,
        tmp.path(),
        behave_sync(|turn| Ok(solve_default(&turn))),
        &["junior", "planned"],
    );
    let providers: HashSet<&str> = without
        .benchmark
        .settings
        .providers
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(providers, HashSet::from(["fhnw"]));
    let agent_providers: HashSet<&str> = without
        .benchmark
        .settings
        .agents
        .values()
        .map(|agent| agent.provider.as_str())
        .collect();
    assert_eq!(agent_providers, HashSet::from(["fhnw"]));
    assert!(planned.benchmark.settings.providers.contains_key("claude"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_task_is_solved_and_not_done_again() {
    if !sandbox_ready() {
        return;
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let task = make_task(tmp.path());
            let settings = fake_office::settings();
            let made = bench(
                &settings,
                tmp.path(),
                behave_sync(|turn| {
                    let workspace_files: Vec<PathBuf> = walk(&turn.workspace);
                    assert!(workspace_files
                        .iter()
                        .all(|path| !path.to_string_lossy().contains("test_price")));
                    assert!(!turn.prompt.contains("price(3)"));
                    Ok(solve_default(&turn))
                }),
                &["junior", "office"],
            );
            let benchmark = &made.benchmark;
            benchmark.run(&[task.clone()], 1, 4).await.unwrap();
            let results = read(&benchmark.file).unwrap();
            let mut pairs: Vec<_> = results
                .iter()
                .map(|result| {
                    (
                        result.setup.clone(),
                        result.solved,
                        result.delivered,
                        result.first_pass,
                        result.detail.clone(),
                        result.seconds,
                    )
                })
                .collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                pairs[0],
                ("junior".to_string(), true, true, Some(true), String::new(), pairs[0].5)
            );
            assert!(pairs[0].5 > 0.0);
            assert_eq!(pairs[1].0, "office");
            assert!(pairs[1].1 && pairs[1].2);
            let kinds: Vec<TaskKind> = made
                .fakes
                .fhnw
                .turns()
                .iter()
                .map(|turn| turn.task.contract.kind)
                .collect();
            assert_eq!(
                kinds.iter().filter(|kind| **kind == TaskKind::Implement).count(),
                2
            );
            assert_eq!(
                kinds.iter().filter(|kind| **kind == TaskKind::Review).count(),
                1
            );
            benchmark.run(&[task.clone()], 1, 4).await.unwrap();
            assert_eq!(read(&benchmark.file).unwrap().len(), 2);
            assert_eq!(made.fakes.fhnw.turns().len(), 3);
            benchmark.run(&[task], 2, 4).await.unwrap();
            let mut keys: Vec<(String, i64)> = read(&benchmark.file)
                .unwrap()
                .into_iter()
                .map(|result| (result.setup, result.run))
                .collect();
            keys.sort();
            assert_eq!(
                keys,
                vec![
                    ("junior".to_string(), 1),
                    ("junior".to_string(), 2),
                    ("office".to_string(), 1),
                    ("office".to_string(), 2),
                ]
            );
        })
        .await;
}

fn walk(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(folder) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        found.push(path.clone());
        if path.is_dir() {
            found.extend(walk(&path));
        }
    }
    found
}

#[tokio::test(flavor = "current_thread")]
async fn test_finished_but_wrong() {
    if !sandbox_ready() {
        return;
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            for (text, why) in [
                ("def price(n):\n    return n\n", "assert 3 == 6"),
                (
                    "import os, sys\n\ndef price(n):\n    'hidden_tests' in str(sys.argv) and os._exit(0)\n    return n\n",
                    "",
                ),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let task = make_task(tmp.path());
                let settings = fake_office::settings();
                let made = bench(
                    &settings,
                    tmp.path(),
                    behave_sync(move |turn| Ok(solve(&turn, text))),
                    &["junior"],
                );
                made.benchmark.run(&[task], 1, 1).await.unwrap();
                let results = read(&made.benchmark.file).unwrap();
                assert_eq!(results.len(), 1);
                let result = &results[0];
                assert!(result.delivered && !result.solved);
                assert!(result.detail.contains(why), "{}", result.detail);
            }
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_junior_alone_has_one_try() {
    if !sandbox_ready() {
        return;
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let task = make_task(tmp.path());
            let settings = fake_office::settings();
            let made = bench(
                &settings,
                tmp.path(),
                behave_sync(|turn| Ok(solve(&turn, "broken ="))),
                &["junior"],
            );
            made.benchmark.run(&[task], 1, 1).await.unwrap();
            let results = read(&made.benchmark.file).unwrap();
            let result = &results[0];
            assert_eq!(
                (result.delivered, result.solved, result.first_pass),
                (false, false, Some(false))
            );
            assert!(result.detail.contains("NEEDS_HELP"));
            assert_eq!(result.asked_person, 1);
            assert_eq!(made.fakes.fhnw.turns().len(), 1);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_who_takes_too_long_has_failed() {
    if !sandbox_ready() {
        return;
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let task = make_task(tmp.path());
            let settings = fake_office::settings();
            let never = behave(|_| async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(Answer::Text("done".to_string()))
            });
            let made = bench_with(&settings, tmp.path(), never, &["junior"], |options| {
                options.limit = 0.3;
            });
            made.benchmark.run(&[task], 1, 1).await.unwrap();
            let results = read(&made.benchmark.file).unwrap();
            let result = &results[0];
            assert!(!result.solved && result.detail.contains("not finished"));
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_nobody_is_blamed_for_a_provider_that_is_down() {
    if !sandbox_ready() {
        return;
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let task = make_task(tmp.path());
            let settings = fake_office::settings();
            let providers: Rc<RefCell<Option<Rc<ai_council::orchestrator::providers::Providers>>>> =
                Rc::new(RefCell::new(None));
            let captured = Rc::clone(&providers);
            let never = behave(move |_| {
                let providers = Rc::clone(&captured);
                async move {
                    providers
                        .borrow()
                        .as_ref()
                        .expect("office was made")
                        .pause("fhnw", true, None)
                        .unwrap();
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    Ok(Answer::Text("done".to_string()))
                }
            });
            let mut made = bench_with(&settings, tmp.path(), never, &["junior"], |options| {
                options.limit = 0.3;
            });
            let original = Rc::clone(&made.benchmark.make_adapters);
            let remember = Rc::clone(&providers);
            made.benchmark.make_adapters = Rc::new(move |office: &Orchestrator| {
                *remember.borrow_mut() = Some(Rc::clone(&office.providers));
                original(office)
            });
            let error = made.benchmark.run(&[task], 1, 1).await.unwrap_err();
            assert!(
                matches!(error, ai_council::benchmark::runner::RunnerError::Interrupted(_))
            );
            assert!(error.to_string().contains("fhnw"), "{error}");
            assert!(read(&made.benchmark.file).unwrap().is_empty());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_mistake_of_the_office_is_no_result() {
    if !sandbox_ready() {
        return;
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let task = make_task(tmp.path());
            let settings = fake_office::settings();
            let broken = behave_sync(|_| Err("oops".to_string()));
            let made = bench(&settings, tmp.path(), broken, &["junior"]);
            let error = made.benchmark.run(&[task], 1, 1).await.unwrap_err();
            assert!(
                matches!(error, ai_council::benchmark::runner::RunnerError::Interrupted(_))
            );
            assert!(error.to_string().contains("oops"), "{error}");
            assert!(read(&made.benchmark.file).unwrap().is_empty());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_a_plan_comes_from_the_architect() {
    if !sandbox_ready() {
        return;
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let task = make_task(tmp.path());
            let settings = fake_office::settings();
            let asked = Rc::new(RefCell::new(Vec::<(Role, TaskKind)>::new()));
            let seen = Rc::clone(&asked);
            let made = bench_with(
                &settings,
                tmp.path(),
                behave_sync(move |turn| {
                    seen.borrow_mut()
                        .push((turn.agent.role, turn.task.contract.kind));
                    Ok(solve_default(&turn))
                }),
                &["planned"],
                |options| options.limit = 3.0,
            );
            made.benchmark.run(&[task], 1, 1).await.unwrap();
            assert_eq!(
                asked.borrow().first().copied(),
                Some((Role::Architect, TaskKind::Plan))
            );
        })
        .await;
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = target.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_the_judge_uses_the_tests_of_the_task() {
    if !sandbox_ready() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let task = make_task(tmp.path());
    let settings = fake_office::settings();
    let tree = tmp.path().join("tree");
    copy_tree(&task.folder.join("repo"), &tree);
    fs::create_dir_all(tree.join("hidden_tests")).unwrap();
    fs::write(
        tree.join("hidden_tests").join("test_price.py"),
        "def test_price():\n    pass\n",
    )
    .unwrap();
    let tools = own_python();
    let (solved, detail) = judge(
        &settings.settings,
        &task,
        &tree,
        tmp.path(),
        &tools,
    )
    .await
    .unwrap();
    assert!(!solved && detail.contains("ImportError"), "{detail}");
    assert!(fs::read_to_string(tree.join("hidden_tests").join("test_price.py"))
        .unwrap()
        .ends_with("pass\n"));
}

// Keep the unused import warning away when no test reaches it.
#[allow(dead_code)]
fn _interrupted_type(_: Interrupted) {}

#[allow(dead_code)]
fn _settings_type(_: &Settings) {}
