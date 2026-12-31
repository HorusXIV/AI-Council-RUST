mod common;

use std::cell::RefCell;
use std::fs;
use std::future::Future;
use std::path::Path;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use ai_council::adapters::base::Adapter;
use ai_council::config::OrderedMap;
use ai_council::github::{Checks, Comment, GitHubError, Review};
use ai_council::models::{
    parse, DataPolicy, Job, JobState, Pull, PullState as P, Role, TaskContract, TaskGraph, TaskKind,
    TaskSpec, TaskState as S,
};
use ai_council::orchestrator::pull_requests::PullRequests;
use ai_council::orchestrator::store::TaskFields;
use ai_council::remote;
use common::base;
use common::fake_github::{
    decision, git, judged, office, shared, FakePull, Hub, OfficeSpec,
};
use common::fake_office::{behave, settings, settle, source, write, Answer, Behave, TestOffice};
use serde_json::json;
use tokio::task::LocalSet;

static OFFICE_SERIAL: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

async fn office_serial() -> tokio::sync::MutexGuard<'static, ()> {
    OFFICE_SERIAL.lock().await
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn merge() -> String {
    decision("merge", "fine", &[], &[])
}

fn comment(id: i64, path: &str, line: i64, body: &str) -> Comment {
    Comment {
        id,
        url: format!("https://x/{id}"),
        path: path.to_string(),
        line: Some(line),
        body: body.to_string(),
        severity: None,
    }
}

#[tokio::test]
async fn test_from_the_objective_to_the_merge_with_one_premium_turn() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let before = git(&["for-each-ref"], &src);
        let answer = decision(
            "merge_after_fixes",
            "Good work",
            &[(11, true, "it crashes, see @max"), (12, false, "the tests need it")],
            &["Guard against empty codes"],
        );
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![answer]).copilot(true),
        )
        .await;
        let hub = o.hub();
        hub.set_answer(Some(Review {
            refused: false,
            body: "The template is ignored".to_string(),
            comments: vec![
                comment(11, "add.py", 11, "note 11"),
                comment(12, "add.py", 12, "note 12"),
            ],
        }));
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(
            (pull.state, o.store.job(&o.job.id).unwrap().state),
            (P::Merged, JobState::Finished)
        );
        let hp = hub.pull().unwrap();
        assert_eq!(
            (
                hub.effort.borrow().clone(),
                hp.base.as_str(),
                hp.branch.as_str()
            ),
            (Some("lite".to_string()), "main", "feat/o")
        );
        assert_eq!(hp.title, "feat: add codes");
        assert!(hp.body.contains("(ada, reviewed by iris)"), "{}", hp.body);
        assert_eq!(
            hub.files.borrow().clone(),
            vec!["AGENTS.md", "add.py", "app.py", "guard.py"]
        );
        let authors = hub.authors.borrow().clone();
        assert!(
            authors.contains("Ada (m)") && authors.contains("Lea"),
            "{authors:?}"
        );
        let turns = judged(&o);
        assert_eq!(turns.len(), 1);
        let prompt = &turns[0].prompt;
        assert!(prompt.contains("[11] add.py:11: note 11"), "{prompt}");
        assert!(prompt.contains("The template is ignored"), "{prompt}");
        assert!(prompt.contains("+++ b/add.py"), "{prompt}");
        let said = hub.said();
        let text = &said[0];
        assert!(
            text.contains("[add.py:11](https://x/11): valid. it crashes, see @\u{200b}max"),
            "{text}"
        );
        assert!(text.contains("not valid. the tests need it"), "{text}");
        let message = hp.message.unwrap_or_default();
        assert!(
            message.contains("Reviewed-by: Codex (m) <codex@ai-council.invalid>"),
            "{message}"
        );
        assert_eq!(
            git(&["for-each-ref"], &src),
            before,
            "the person's repository was changed"
        );
        assert_eq!(git(&["branch", "--list", "feat/*"], &shared), "");
    })
    .await;
}

#[tokio::test]
async fn test_without_copilot_the_senior_reviews_alone() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
        assert!(!hub.asked().contains(&"request_copilot".to_string()));
        assert!(!judged(&o)[0].prompt.contains("Copilot reviewed"));
    })
    .await;
}

#[tokio::test]
async fn test_copilot_does_not_answer() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        config.github.wait_for_copilot = 0.3;
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![merge()]).copilot(true),
        )
        .await;
        let hub = o.hub();
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
        assert!(
            hub.asked()
                .iter()
                .filter(|name| *name == "copilot_review")
                .count()
                > 2
        );
    })
    .await;
}

#[tokio::test]
async fn test_copilot_refuses() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![merge()]).copilot(true),
        )
        .await;
        let hub = o.hub();
        let notes = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&notes);
        *o.pulls.before_ask_senior.borrow_mut() = Some(Rc::new(move |_job, _pull, note| {
            seen.borrow_mut().push(note.to_string());
        }));
        hub.set_answer(Some(Review {
            refused: true,
            body: "Copilot was unable to review this: no quota".to_string(),
            comments: Vec::new(),
        }));
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!((pull.state, pull.review.as_str()), (P::Merged, ""));
        assert_eq!(
            hub.asked()
                .iter()
                .filter(|name| *name == "request_copilot")
                .count(),
            1
        );
        assert_eq!(
            *notes.borrow(),
            vec!["without Copilot: Copilot was unable to review this: no quota"]
        );
        let codex = o.fakes.get("codex").unwrap();
        let last = codex.turns().last().cloned().unwrap();
        assert!(!last.prompt.contains("unable to review"), "{}", last.prompt);
    })
    .await;
}

#[tokio::test]
async fn test_no_more_expensive_review_if_the_cheap_one_is_not_possible() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![merge()]).copilot(true),
        )
        .await;
        let hub = o.hub();
        hub.set_trouble(
            "request_copilot",
            vec![GitHubError::new("INVALID_REVIEW_EFFORT", Some(422))],
        );
        settle(&o).await;
        assert_eq!(
            hub.asked()
                .iter()
                .filter(|name| *name == "request_copilot")
                .count(),
            1
        );
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
        let note: String = o
            .db
            .value("SELECT data FROM events WHERE kind = 'pull.judging'", &[])
            .unwrap()
            .unwrap();
        assert!(note.contains("INVALID_REVIEW_EFFORT"), "{note}");
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_who_wants_to_see_the_corrections() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        for name in ["claude", "codex"] {
            config.providers.get_mut(name).unwrap().max_per_day = Some(25);
        }
        let first = decision("show_fixes", "Unsafe", &[], &["Guard it", "Lock it"]);
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![first, merge()]),
        )
        .await;
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
        let turns = judged(&o);
        assert_eq!(turns.len(), 2);
        let ids: std::collections::HashSet<&str> =
            turns.iter().map(|turn| turn.agent.id.as_str()).collect();
        assert_eq!(
            ids,
            std::collections::HashSet::from(["claude", "codex"]),
            "the cost was not spread"
        );
        let second = &turns[1].prompt;
        assert!(second.contains("do Guard it"), "{second}");
        assert!(second.contains("+++ b/correct.py"), "{second}");
        assert!(!second.contains("+++ b/add.py"), "{second}");
    })
    .await;
}

#[tokio::test]
async fn test_seniors_are_not_asked_for_ever() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let first = decision("show_fixes", "Unsafe", &[], &["Guard it"]);
        let second = decision("show_fixes", "Unsafe", &[], &["Lock it"]);
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![first, second]),
        )
        .await;
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(pull.note.contains("after 2 decisions"), "{}", pull.note);
        assert!(!o.hub().pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_what_stops_a_merge() {
    let _guard = office_serial().await;
    local(async {
        for (change, why) in [
            ("people", "max asked for changes"),
            ("checks", "checks on GitHub failed: tests"),
            ("mergeable", "it conflicts with main"),
        ] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
            let hub = o.hub();
            match change {
                "people" => hub.set_people(vec!["max".to_string()]),
                "checks" => hub.set_checks((Checks::Failed, vec!["tests".to_string()])),
                _ => hub.set_mergeable(Some(false)),
            }
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert_eq!((pull.state, pull.note.as_str()), (P::Person, why));
            assert!(!hub.pull().unwrap().merged);
            assert_eq!(o.store.job(&o.job.id).unwrap().state, JobState::Finished);
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_change_next_to_a_key_is_for_the_person() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        fs::write(
            src.join("app.py"),
            format!("x = 1\nkey = '{}'\n", base::KEY),
        )
        .unwrap();
        git(
            &["-c", "user.name=u", "-c", "user.email=u@x", "commit", "-qam", "2"],
            &src,
        );
        git(&["push", "-q", "origin", "main"], &src);
        let mut config = settings();
        let script = behave(|turn, _office| async move {
            write(
                &turn,
                "app.py",
                &format!("x = 2\nkey = '{}'\n", base::KEY),
            );
            Ok(Answer::from(""))
        });
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![merge()]).behave(script),
        )
        .await;
        let hub = o.hub();
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(
            (pull.state, pull.note.as_str()),
            (
                P::Person,
                "it is not sent to GitHub, because these hold a key: app.py"
            )
        );
        assert!(judged(&o).is_empty());
        assert!(hub.pull().is_none());
        assert_eq!(
            git(&["branch", "--format=%(refname:short)"], &hub.folder),
            "main"
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_new_key_never_gets_to_github() {
    let _guard = office_serial().await;
    local(async {
        for where_ in ["content", "name"] {
            for corrected in [true, false] {
                remote::clear_hooks();
                let tmp = tempfile::tempdir().unwrap();
                let src = source(tmp.path());
                let shared = shared(tmp.path(), &src);
                let mut config = settings();
                let turns = Rc::new(RefCell::new(Vec::new()));
                let saved = Rc::clone(&turns);
                let script = behave(move |turn, _office| {
                    let saved = Rc::clone(&saved);
                    async move {
                        saved.borrow_mut().push(turn.clone());
                        let bad = saved.borrow().len() == 1 || !corrected;
                        for entry in fs::read_dir(&turn.workspace).unwrap() {
                            let path = entry.unwrap().path();
                            if path.extension().and_then(|value| value.to_str()) == Some("py") {
                                if path
                                    .file_name()
                                    .and_then(|value| value.to_str())
                                    .is_some_and(|name| name.contains(base::KEY))
                                {
                                    let _ = fs::remove_file(&path);
                                }
                            }
                        }
                        let name = if bad && where_ == "name" {
                            format!("{}.py", base::KEY)
                        } else {
                            "codes.py".to_string()
                        };
                        let body = format!("x = '{}'\n", if bad { base::KEY } else { "" });
                        write(&turn, &name, &body);
                        Ok(Answer::from(""))
                    }
                });
                let o = office(
                    &mut config,
                    &src,
                    &shared,
                    OfficeSpec::new(vec![merge()]).behave(script),
                )
                .await;
                let hub = o.hub();
                settle(&o).await;
                let sent = git(&["log", "--all", "-p", "--format=%s"], &hub.folder);
                assert!(!sent.contains(base::KEY), "{where_} {corrected}");
                let prompts: String = turns
                    .borrow()
                    .iter()
                    .map(|turn| turn.prompt.clone())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(!prompts.contains(base::KEY), "{where_} {corrected}");
                assert_eq!(
                    o.pulls.get(&o.job.id).unwrap().unwrap().state == P::Merged,
                    corrected,
                    "{where_} {corrected}"
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_the_senior_is_told_which_files_cannot_be_shown() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let script = behave(|turn, _office| async move {
            write(&turn, "app.py", "x = 2\n");
            fs::write(turn.workspace.join("logo.png"), b"\x89PNG\0").unwrap();
            Ok(Answer::from(""))
        });
        let answer = decision("person", "the logo matters", &[], &[]);
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![answer]).behave(script),
        )
        .await;
        settle(&o).await;
        let turns = judged(&o);
        assert_eq!(turns.len(), 1);
        let prompt = &turns[0].prompt;
        assert!(prompt.contains("+x = 2"), "{prompt}");
        assert!(prompt.contains("- logo.png (not text)"), "{prompt}");
    })
    .await;
}

#[tokio::test]
async fn test_work_that_may_not_leave_is_not_sent_to_github() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        config
            .agents
            .insert("otto".to_string(), base::agent("otto", Role::JuniorExplorer));
        let look = json!({
            "objective": "Look",
            "kind": "research",
            "role": "junior_explorer",
            "data_policy": "local_only",
        });
        let script = behave(|turn, _office| async move {
            if turn.task.contract.kind == TaskKind::Research {
                return Ok(Answer::from("what only we may know"));
            }
            write(&turn, "codes.py", "x\n");
            Ok(Answer::from(""))
        });
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![merge()])
                .behave(script)
                .task("a", json!({"objective": "Add codes"}))
                .task("b", look),
        )
        .await;
        let hub = o.hub();
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(pull.note.contains("may not leave"), "{}", pull.note);
        assert!(hub.asked().is_empty(), "{:?}", hub.asked());
        assert_eq!(
            git(&["branch", "--format=%(refname:short)"], &hub.folder),
            "main"
        );
    })
    .await;
}

#[tokio::test]
async fn test_work_that_may_not_leave_any_more_is_not_sent_either() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        let once = Rc::new(std::cell::Cell::new(false));
        let weak = Rc::downgrade(&o);
        let done = Rc::clone(&once);
        remote::set_hooks(remote::RemoteHooks {
            tip_before: Some(Rc::new(move || {
                if done.replace(true) {
                    return;
                }
                if let Some(o) = weak.upgrade() {
                    let secret: TaskContract = parse(json!({
                        "objective": "Look",
                        "kind": "research",
                        "role": "junior_explorer",
                        "data_policy": "local_only",
                    }))
                    .unwrap();
                    let graph = TaskGraph {
                        tasks: vec![TaskSpec {
                            key: "s".to_string(),
                            depends_on: Vec::new(),
                            priority: 0,
                            contract: secret,
                        }],
                    };
                    o.store.submit(&o.job.id, &graph).unwrap();
                }
            })),
            ..Default::default()
        });
        let mut pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        o.pulls.step(&mut pull).await.unwrap();
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Closed);
        let mut stored = o.pulls.get(&o.job.id).unwrap().unwrap();
        o.pulls.save(&mut stored, Some(P::Working), "").unwrap();
        *o.pulls.commits_hook.borrow_mut() = Some(Rc::new(|_job, _base| Ok(1)));
        let mut pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        o.pulls.step(&mut pull).await.unwrap();
        remote::clear_hooks();
        let stored = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(stored.state, P::Person);
        assert!(stored.note.contains("may not leave"), "{}", stored.note);
        assert_eq!(
            git(&["branch", "--format=%(refname:short)"], &hub.folder),
            "main"
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_question_that_would_have_to_be_cut_is_for_the_person() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        o.pulls.max_prompt.set(500);
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(
            pull.note.contains("too large for a senior agent"),
            "{}",
            pull.note
        );
        assert!(judged(&o).is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_the_senior_is_named_as_when_it_decided() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        let weak = Rc::downgrade(&o);
        *o.pulls.before_act_on_judgement.borrow_mut() = Some(Rc::new(move || {
            if let Some(o) = weak.upgrade() {
                let names: Vec<String> = o.office.adapters.borrow().keys().cloned().collect();
                let mut adapters = o.office.adapters.borrow_mut();
                for name in names {
                    adapters.remove(&name);
                }
            }
        }));
        settle(&o).await;
        let pull = hub.pull().unwrap();
        assert!(pull.merged);
        let said = hub.said();
        assert!(
            said[0].contains("by Codex (m), senior agent"),
            "{}",
            said[0]
        );
        let message = pull.message.unwrap_or_default();
        assert!(
            message.contains("Reviewed-by: Codex (m) <codex@ai-council.invalid>"),
            "{message}"
        );
    })
    .await;
}

#[tokio::test]
async fn test_no_key_gets_to_github_in_a_text() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let answer = decision("merge", &format!("even with {}", base::KEY), &[], &[]);
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![answer]).task(
                "a",
                json!({"objective": format!("Use {} for codes", base::KEY)}),
            ),
        )
        .await;
        let hub = o.hub();
        o.pulls
            .decisions
            .record(
                &o.job.id,
                "ada",
                "Where",
                &format!("We use {}.", base::KEY),
                None,
                DataPolicy::Unset,
                None,
            )
            .unwrap();
        settle(&o).await;
        let pull = hub.pull().unwrap();
        assert!(pull.merged);
        let said = hub.said();
        assert_eq!(said.len(), 1);
        assert!(pull.body.contains("[key removed]"), "{}", pull.body);
        assert!(said[0].contains("[key removed]"), "{}", said[0]);
        let combined = format!(
            "{} {} {} {} {} {}",
            pull.branch, pull.base, pull.title, pull.body, pull.message.as_deref().unwrap_or(""), said[0]
        )
        .to_lowercase();
        assert!(!combined.contains(&base::KEY.to_lowercase()), "{combined}");
        let messages = git(&["log", "--format=%B", &pull.sha.unwrap()], &hub.folder);
        assert!(!messages.contains(base::KEY), "{messages}");
        assert!(messages.contains("[key removed]"), "{messages}");
    })
    .await;
}

#[tokio::test]
async fn test_a_lost_decision_is_for_the_person() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        o.pulls.set_result(Rc::new(|_| String::new()));
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(pull.note.contains("is lost"), "{}", pull.note);
        assert!(!hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_waiting_for_the_checks_on_github() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        o.hub().set_checks((Checks::Running, Vec::new()));
        let watching = Rc::clone(&o);
        let finish = async move {
            common::fake_office::until(
                || {
                    watching
                        .pulls
                        .get(&watching.job.id)
                        .unwrap()
                        .map(|pull| pull.state)
                        == Some(P::Merging)
                },
                10.0,
            )
            .await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!watching.hub().pull().unwrap().merged);
            watching.hub().set_checks((Checks::Passed, Vec::new()));
        };
        let (_ended, ()) = tokio::join!(settle(&o), finish);
        assert!(o.hub().pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_a_person_decides_if_no_senior_may() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(Vec::new())).await;
        o.pulls.set_look_at_persons(0.1);
        let mut adapters = OrderedMap::new();
        adapters.insert(
            "fhnw".to_string(),
            Rc::clone(&o.fake) as Rc<dyn Adapter>,
        );
        o.office.set_adapters(adapters);
        let hub = o.hub();
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(pull.note.contains("no senior agent"), "{}", pull.note);
        assert!(hub.said().is_empty());
        hub.update_pull(|pull| {
            pull.open = false;
            pull.merged = true;
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let due = o.pulls.due().unwrap();
        let mut pull = due.into_iter().next().unwrap();
        o.pulls.step(&mut pull).await.unwrap();
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
    })
    .await;
}

#[tokio::test]
async fn test_a_senior_may_leave_it_to_a_person() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let answer = decision("person", "The objective contradicts itself", &[], &[]);
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![answer])).await;
        let hub = o.hub();
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(pull.note.contains("contradicts itself"), "{}", pull.note);
        let said = hub.said();
        assert!(said[0].contains("A person should decide"), "{}", said[0]);
    })
    .await;
}

#[tokio::test]
async fn test_somebody_else_pushes() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let shared_for = shared.clone();
        let script = behave(move |turn, _office| {
            let shared = shared_for.clone();
            async move {
                let first = turn
                    .task
                    .contract
                    .objective
                    .split_whitespace()
                    .next()
                    .unwrap_or("work")
                    .to_lowercase();
                write(&turn, &format!("{first}.py"), "x\n");
                if turn.task.contract.objective.starts_with("Guard") {
                    let other = git(
                        &["commit-tree", "-m", "x", "-p", "feat/o", "feat/o^{tree}"],
                        &shared,
                    );
                    git(&["update-ref", "refs/heads/feat/o", &other], &shared);
                }
                Ok(Answer::from(""))
            }
        });
        let answer = decision("merge_after_fixes", "fine", &[], &["Guard it"]);
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![answer]).behave(script),
        )
        .await;
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(
            (pull.state, pull.note.as_str()),
            (P::Person, "somebody else pushed to feat/o")
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_branch_of_somebody_else_is_left_alone() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let main = git(&["rev-parse", "main"], &shared);
        git(&["update-ref", "refs/heads/feat/o", &main], &shared);
        let tree = format!("{main}^{{tree}}");
        let commit = git(&["commit-tree", "-m", "x", &tree], &shared);
        git(&["update-ref", "refs/heads/feat/o", &commit], &shared);
        let theirs = git(&["rev-parse", "feat/o"], &shared);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        settle(&o).await;
        assert_eq!(hub.pull().unwrap().branch, "feat/o-2");
        assert_eq!(git(&["rev-parse", "feat/o"], &shared), theirs);
    })
    .await;
}

#[tokio::test]
async fn test_unfinished_work_is_shown_but_not_merged() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let script = behave(|turn, office| async move {
            if turn.task.contract.objective == "b" {
                office
                    .store
                    .transition(&turn.task.id, S::Cancelled, "not needed", TaskFields::default())
                    .unwrap();
            } else {
                write(&turn, "a.py", "x\n");
            }
            Ok(Answer::from(""))
        });
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(Vec::new())
                .behave(script)
                .task("a", json!({}))
                .task("b", json!({})),
        )
        .await;
        let hub = o.hub();
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert_eq!(pull.note, "1 of the tasks were not finished");
        assert!(
            hub.pull().unwrap().body.contains("## Not included"),
            "{}",
            hub.pull().unwrap().body
        );
        assert!(judged(&o).is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_nothing_was_changed() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let script = behave(|turn, office| async move {
            office
                .store
                .transition(&turn.task.id, S::Cancelled, "not needed", TaskFields::default())
                .unwrap();
            Ok(Answer::from(""))
        });
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(Vec::new()).behave(script),
        )
        .await;
        let hub = o.hub();
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Closed);
        assert!(hub.pull().is_none());
    })
    .await;
}
