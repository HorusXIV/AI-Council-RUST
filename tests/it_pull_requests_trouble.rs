mod common;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use ai_council::github::{Comment, GitHubError, Review};
use ai_council::models::{
    parse, DataPolicy, JobState, PullState as P, Role, TaskContract, TaskKind, TaskState as S,
};
use ai_council::remote;
use ai_council::workspace::Workspaces;
use common::base;
use common::fake_github::{decision, git, judged, office, shared, FakePull, OfficeSpec};
use common::fake_office::{behave, settings, settle, source, write, Answer};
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

fn note_comment() -> Comment {
    Comment {
        id: 11,
        url: "https://x/11".to_string(),
        path: "add.py".to_string(),
        line: Some(1),
        body: "look here".to_string(),
        severity: None,
    }
}

#[tokio::test]
async fn test_github_is_down_for_a_moment() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        o.pulls.set_retry(0.01);
        hub.fail_many(
            "open",
            [
                GitHubError::new("error connecting", None),
                GitHubError::new("oops", Some(502)),
            ],
        );
        hub.fail("merge", GitHubError::new("x", Some(500)));
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
        assert_eq!(
            hub.asked().iter().filter(|name| *name == "open").count(),
            3
        );
    })
    .await;
}

#[tokio::test]
async fn test_github_refuses() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        hub.set_trouble(
            "merge",
            vec![GitHubError::new(
                "At least 1 approving review is required",
                Some(405),
            )],
        );
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(pull.note.contains("approving review"), "{}", pull.note);
        assert_eq!(
            hub.asked().iter().filter(|name| *name == "merge").count(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_review_that_is_there_already_is_not_paid_again() {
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
        hub.set_review(Some(Review {
            refused: false,
            body: String::new(),
            comments: Vec::new(),
        }));
        settle(&o).await;
        assert!(!hub.asked().contains(&"request_copilot".to_string()));
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
    })
    .await;
}

#[tokio::test]
async fn test_a_crash_right_after_something_happened_on_github() {
    let _guard = office_serial().await;
    local(async {
        for after in ["open", "comment", "merge"] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
            let hub = o.hub();
            let lost = Rc::new(Cell::new(false));
            let first = Rc::clone(&lost);
            hub.on_after(
                after,
                Rc::new(move |_hub| {
                    if !first.replace(true) {
                        panic!("simulated crash after {after}");
                    }
                }),
            );
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert!(lost.get(), "{after}");
            assert_eq!((pull.state, pull.note.as_str()), (P::Merged, ""), "{after}");
            assert_eq!(judged(&o).len(), 1, "{after}");
            assert!(
                hub.tip(&pull.branch).is_empty(),
                "the merged branch is still there"
            );
            assert_eq!(hub.said().len(), 1, "the decision was written down twice");
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_job_that_is_cancelled_during_the_checks_is_not_merged() {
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
        hub.on_before(
            "checks",
            Rc::new(move |_hub| {
                if let Some(o) = weak.upgrade() {
                    o.store.cancel_job(&o.job.id, "no").unwrap();
                }
            }),
        );
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert_eq!(pull.note, "the job was cancelled");
        assert!(!hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_a_pull_request_that_goes_somewhere_else_now() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        hub.on_after(
            "comment",
            Rc::new(|hub| hub.update_pull(|pull| pull.base = "release".to_string())),
        );
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(
            pull.note
                .contains("goes into release now, not into main"),
            "{}",
            pull.note
        );
        assert!(!hub.pull().unwrap().merged);
    })
    .await;
}

#[tokio::test]
async fn test_a_crash_while_the_branch_changes() {
    let _guard = office_serial().await;
    local(async {
        for name in ["push", "delete"] {
            for done in [true, false] {
                remote::clear_hooks();
                let tmp = tempfile::tempdir().unwrap();
                let src = source(tmp.path());
                let shared = shared(tmp.path(), &src);
                let mut config = settings();
                let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
                let hub = o.hub();
                let lost = Rc::new(Cell::new(false));
                let first = Rc::clone(&lost);
                let crash: Rc<dyn Fn()> = Rc::new(move || {
                    if !first.replace(true) {
                        panic!("simulated crash during {name}");
                    }
                });
                let hooks = match (name, done) {
                    ("push", true) => remote::RemoteHooks {
                        push_after: Some(crash),
                        ..Default::default()
                    },
                    ("push", false) => remote::RemoteHooks {
                        push_before: Some(crash),
                        ..Default::default()
                    },
                    ("delete", true) => remote::RemoteHooks {
                        delete_after: Some(crash),
                        ..Default::default()
                    },
                    _ => remote::RemoteHooks {
                        delete_before: Some(crash),
                        ..Default::default()
                    },
                };
                remote::set_hooks(hooks);
                settle(&o).await;
                remote::clear_hooks();
                let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
                assert!(lost.get(), "{name} {done}");
                assert_eq!(
                    (pull.state, pull.note.as_str(), pull.branch.as_str()),
                    (P::Merged, "", "feat/o"),
                    "{name} {done}"
                );
                assert!(hub.tip("feat/o").is_empty(), "{name} {done}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_what_a_person_does_while_the_office_is_down() {
    let _guard = office_serial().await;
    local(async {
        for (meanwhile, state, why) in [
            (
                "base",
                P::Person,
                "goes into release now, not into main",
            ),
            ("own", P::Person, "is not about the branch feat/o"),
            ("closed", P::Closed, "by a person"),
            ("merged", P::Merged, "by a person"),
        ] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
            let hub = o.hub();
            let lost = Rc::new(Cell::new(false));
            let first = Rc::clone(&lost);
            hub.on_after(
                "open",
                Rc::new(move |hub| {
                    if !first.replace(true) {
                        match meanwhile {
                            "base" => hub.update_pull(|pull| pull.base = "release".to_string()),
                            "own" => hub.update_pull(|pull| pull.own = Some(false)),
                            "closed" => hub.update_pull(|pull| pull.open = false),
                            _ => hub.update_pull(|pull| {
                                pull.open = false;
                                pull.merged = true;
                            }),
                        }
                        panic!("simulated crash after open");
                    }
                }),
            );
            assert!(!lost.get(), "{meanwhile}");
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert!(lost.get(), "{meanwhile}");
            assert_eq!(pull.state, state, "{meanwhile}");
            assert!(pull.note.contains(why), "{}", pull.note);
            assert_eq!(pull.number, Some(1), "{meanwhile}");
            assert!(judged(&o).is_empty(), "{meanwhile}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_an_old_pull_request_with_the_same_name() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        hub.set_pull(Some(FakePull {
            branch: "feat/o".to_string(),
            base: "main".to_string(),
            open: false,
            merged: true,
            sha: Some("old".to_string()),
            ..Default::default()
        }));
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
        assert_eq!(hub.pull().unwrap().title, "feat: add codes");
    })
    .await;
}

#[tokio::test]
async fn test_the_same_commit_on_a_branch_of_somebody_else() {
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
        let shared_dir = shared.clone();
        remote::set_hooks(remote::RemoteHooks {
            tip_before: Some(Rc::new(move || {
                if let Some(o) = weak.upgrade() {
                    if git(&["branch", "--list", "feat/o"], &shared_dir).is_empty() {
                        let clone = o.workspaces.repo(&o.job.id);
                        let branch = Workspaces::branch(&o.job.id, None);
                        git(
                            &[
                                "fetch",
                                "-q",
                                clone.to_str().expect("clone path"),
                                &format!("{branch}:refs/heads/feat/o"),
                            ],
                            &shared_dir,
                        );
                    }
                }
            })),
            ..Default::default()
        });
        settle(&o).await;
        remote::clear_hooks();
        let pull = hub.pull().unwrap();
        assert_eq!(pull.branch, "feat/o-2");
        assert!(!hub.tip("feat/o").is_empty());
        assert!(hub.tip("feat/o-2").is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_somebody_goes_on_with_the_merged_branch() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        let theirs = Rc::new(RefCell::new(Vec::<String>::new()));
        let saved = Rc::clone(&theirs);
        let shared_dir = shared.clone();
        hub.on_after(
            "merge",
            Rc::new(move |_hub| {
                let other = git(
                    &["commit-tree", "-m", "x", "-p", "feat/o", "feat/o^{tree}"],
                    &shared_dir,
                );
                git(&["update-ref", "refs/heads/feat/o", &other], &shared_dir);
                saved.borrow_mut().push(other);
            }),
        );
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Merged);
        assert!(
            pull.note
                .contains("still on GitHub, because somebody pushed"),
            "{}",
            pull.note
        );
        assert_eq!(hub.tip("feat/o"), theirs.borrow()[0]);
    })
    .await;
}

#[tokio::test]
async fn test_github_notices_a_push_late() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let answer = decision("merge_after_fixes", "fine", &[], &["Guard it"]);
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![answer])).await;
        o.pulls.set_retry(0.01);
        let hub = o.hub();
        let late = Rc::new(RefCell::new(Vec::<String>::new()));
        let saved = Rc::clone(&late);
        let weak = Rc::downgrade(&o);
        hub.set_after_look(Some(Rc::new(move |mut found| {
            if let Some(o) = weak.upgrade() {
                if o.pulls
                    .get(&o.job.id)
                    .ok()
                    .flatten()
                    .is_some_and(|pull| pull.state == P::Merging)
                    && saved.borrow().len() < 3
                {
                    saved.borrow_mut().push(found.head.clone());
                    found.head = "the commit before".to_string();
                }
            }
            found
        })));
        settle(&o).await;
        assert_eq!(late.borrow().len(), 3);
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
    })
    .await;
}

#[tokio::test]
async fn test_a_job_that_is_cancelled_while_github_works() {
    let _guard = office_serial().await;
    local(async {
        for (during, state, number) in [
            ("push", P::Closed, None),
            ("open", P::Person, Some(1)),
            ("copilot_review", P::Person, Some(1)),
            ("comment", P::Person, Some(1)),
        ] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let o = office(
                &mut config,
                &src,
                &shared,
                OfficeSpec::new(vec![merge()]).copilot(during == "copilot_review"),
            )
            .await;
            let hub = o.hub();
            let weak = Rc::downgrade(&o);
            let cancel_office: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(o) = weak.upgrade() {
                    if during != "copilot_review"
                        || o.pulls
                            .get(&o.job.id)
                            .ok()
                            .flatten()
                            .is_some_and(|pull| pull.state == P::Reviewing)
                    {
                        o.store.cancel_job(&o.job.id, "no").unwrap();
                    }
                }
            });
            match during {
                "push" => remote::set_hooks(remote::RemoteHooks {
                    push_after: Some(cancel_office),
                    ..Default::default()
                }),
                _ => {
                    let cancel = Rc::clone(&cancel_office);
                    hub.on_after(during, Rc::new(move |_| cancel()));
                }
            }
            settle(&o).await;
            remote::clear_hooks();
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert_eq!((pull.state, pull.note.as_str(), pull.number), (state, "the job was cancelled", number), "{during}");
            assert_eq!(
                hub.asked().contains(&"open".to_string()),
                during != "push",
                "{during}"
            );
            assert!(!hub.asked().contains(&"merge".to_string()), "{during}");
            assert_eq!(judged(&o).len(), usize::from(during == "comment"), "{during}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_job_that_is_paused_while_github_works() {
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
        remote::set_hooks(remote::RemoteHooks {
            push_after: Some(Rc::new(move || {
                if let Some(o) = weak.upgrade() {
                    o.store.set_job_state(&o.job.id, JobState::Paused).unwrap();
                }
            })),
            ..Default::default()
        });
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Working);
        assert!(!hub.asked().contains(&"open".to_string()));
        o.store.set_job_state(&o.job.id, JobState::Active).unwrap();
        remote::clear_hooks();
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
    })
    .await;
}

#[tokio::test]
async fn test_data_that_may_not_leave_any_more_while_github_works() {
    let _guard = office_serial().await;
    local(async {
        for (during, never) in [
            ("push", "open"),
            ("open", "request_copilot"),
            ("comment", "merge"),
        ] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let o = office(
                &mut config,
                &src,
                &shared,
                OfficeSpec::new(vec![merge()]).copilot(during == "open"),
            )
            .await;
            let hub = o.hub();
            let weak = Rc::downgrade(&o);
            let close: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(o) = weak.upgrade() {
                    *o.pulls.policies_hook.borrow_mut() =
                        Some(Rc::new(|_| vec![DataPolicy::LocalOnly]));
                }
            });
            match during {
                "push" => remote::set_hooks(remote::RemoteHooks {
                    push_after: Some(close),
                    ..Default::default()
                }),
                _ => {
                    let close_hub = Rc::clone(&close);
                    hub.on_after(during, Rc::new(move |_| close_hub()));
                }
            }
            settle(&o).await;
            remote::clear_hooks();
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert_eq!(pull.state, P::Person, "{during}");
            assert!(pull.note.contains("may not leave"), "{}", pull.note);
            assert!(!hub.asked().contains(&never.to_string()), "{during}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_research_that_failed_next_to_finished_work() {
    let _guard = office_serial().await;
    local(async {
        for delegated in [false, true] {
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
            });
            let script = behave(move |turn, office| async move {
                if turn.task.contract.kind == TaskKind::Research {
                    office
                        .store
                        .transition(&turn.task.id, S::Cancelled, "no answer", Default::default())
                        .unwrap();
                    return Ok(Answer::from("nothing"));
                }
                if delegated {
                    let contract: TaskContract = parse(json!({
                        "objective": "Look",
                        "kind": "research",
                        "role": "junior_explorer",
                    }))
                    .unwrap();
                    let child = office
                        .store
                        .delegate(&turn.task.id, &contract, "c", "ada", None)
                        .unwrap();
                    office
                        .store
                        .transition(&child.id, S::Cancelled, "no answer", Default::default())
                        .unwrap();
                }
                write(&turn, "codes.py", "x\n");
                Ok(Answer::from(""))
            });
            let mut spec = OfficeSpec::new(vec![merge()])
                .behave(script)
                .task("a", json!({"objective": "Add codes"}));
            if !delegated {
                spec = spec.task("b", look);
            }
            let o = office(&mut config, &src, &shared, spec).await;
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            let expected = if delegated { P::Merged } else { P::Person };
            assert_eq!(pull.state, expected, "delegated={delegated}");
            assert!(
                delegated || pull.note == "1 of the tasks were not finished",
                "{}",
                pull.note
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_every_comment_of_copilot_needs_one_answer() {
    let _guard = office_serial().await;
    local(async {
        for ids in [vec![], vec![11, 11], vec![11, 99], vec![99]] {
            for corrected in [true, false] {
                remote::clear_hooks();
                let tmp = tempfile::tempdir().unwrap();
                let src = source(tmp.path());
                let shared = shared(tmp.path(), &src);
                let mut config = settings();
                let comments: Vec<(i64, bool, &str)> =
                    ids.iter().map(|id| (*id, false, "no")).collect();
                let bad = decision("merge", "fine", &comments, &[]);
                let second = if corrected {
                    decision("merge", "fine", &[(11, false, "no")], &[])
                } else {
                    bad.clone()
                };
                let o = office(
                    &mut config,
                    &src,
                    &shared,
                    OfficeSpec::new(vec![bad, second]).copilot(true),
                )
                .await;
                o.hub().set_answer(Some(Review {
                    refused: false,
                    body: String::new(),
                    comments: vec![note_comment()],
                }));
                settle(&o).await;
                let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
                assert_eq!(pull.state == P::Merged, corrected, "{ids:?} {corrected}");
                let turns = judged(&o);
                assert_eq!(turns.len(), 2, "{ids:?} {corrected}");
                let mentioned = turns
                    .iter()
                    .filter(|turn| turn.prompt.contains("their numbers are: 11"))
                    .count();
                assert_eq!(mentioned, 1, "nobody said what was wrong {ids:?} {corrected}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_copilot_is_never_paid_twice() {
    let _guard = office_serial().await;
    local(async {
        for comes in [true, false] {
            for how in ["crash", "error"] {
                remote::clear_hooks();
                let tmp = tempfile::tempdir().unwrap();
                let src = source(tmp.path());
                let shared = shared(tmp.path(), &src);
                let mut config = settings();
                config.github.wait_for_copilot = 0.5;
                let answer = if comes {
                    decision("merge", "fine", &[(11, false, "no")], &[])
                } else {
                    decision("merge", "fine", &[], &[])
                };
                let o = office(
                    &mut config,
                    &src,
                    &shared,
                    OfficeSpec::new(vec![answer])
                        .copilot(true)
                        .task("a", json!({"objective": "Add codes", "risk": "medium"})),
                )
                .await;
                o.pulls.set_retry(0.01);
                let hub = o.hub();
                let paid = Rc::new(Cell::new(0usize));
                let count = Rc::clone(&paid);
                let weak = Rc::downgrade(&hub);
                let mode = how.to_string();
                hub.set_request_copilot_override(Some(Rc::new(move |_hub| {
                    count.set(count.get() + 1);
                    let weak = weak.clone();
                    tokio::task::spawn_local(async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        if let Some(hub) = weak.upgrade() {
                            let answer = hub.answer.borrow().clone();
                            *hub.review.borrow_mut() = answer;
                        }
                    });
                    if mode == "crash" {
                        panic!("simulated crash in request_copilot");
                    }
                    Err(GitHubError::new("bad gateway", Some(502)))
                })));
                hub.set_answer(if comes {
                    Some(Review {
                        refused: false,
                        body: String::new(),
                        comments: vec![note_comment()],
                    })
                } else {
                    None
                });
                settle(&o).await;
                let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
                assert_eq!(pull.state, P::Merged, "comes={comes} how={how}");
                assert_eq!(paid.get(), 1, "comes={comes} how={how}");
                let turns = judged(&o);
                assert_eq!(
                    turns[0].prompt.contains("look here"),
                    comes,
                    "comes={comes} how={how}"
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_copilot_is_asked_again_if_github_had_no_time() {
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
        o.pulls.set_retry(0.01);
        let hub = o.hub();
        hub.set_trouble(
            "request_copilot",
            vec![GitHubError::new("too many", Some(429))],
        );
        hub.set_answer(Some(Review {
            refused: false,
            body: String::new(),
            comments: Vec::new(),
        }));
        settle(&o).await;
        assert_eq!(o.pulls.get(&o.job.id).unwrap().unwrap().state, P::Merged);
        assert_eq!(
            hub.asked()
                .iter()
                .filter(|name| *name == "request_copilot")
                .count(),
            2
        );
    })
    .await;
}
