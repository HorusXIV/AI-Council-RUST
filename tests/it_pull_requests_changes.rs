mod common;

use std::cell::RefCell;
use std::fs;
use std::future::Future;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use ai_council::models::{DataPolicy, PullState as P, TaskState as S};
use ai_council::remote;
use ai_council::workspace::WorkspaceError;
use common::base;
use common::fake_github::{decision, git, judged, office, shared, OfficeSpec, REPO};
use common::fake_office::{behave, settings, settle, source, write, Answer, TestOffice};
use regex::Regex;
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

fn keep_a_key(source: &std::path::Path) {
    fs::write(
        source.join("cfg.py"),
        format!("a = 1\nkey = '{}'\n", base::KEY),
    )
    .unwrap();
    git(&["add", "-A"], source);
    git(
        &[
            "-c",
            "user.name=u",
            "-c",
            "user.email=u@x",
            "commit",
            "-qm",
            "2",
        ],
        source,
    );
    git(&["push", "-q", "origin", "main"], source);
}

fn meanwhile(kind: &str, office: &TestOffice, shared: &std::path::Path) {
    match kind {
        "retarget" => office
            .hub()
            .update_pull(|pull| pull.base = "release".to_string()),
        _ => {
            let other = git(
                &["commit-tree", "-m", "x", "-p", "feat/o", "feat/o^{tree}"],
                shared,
            );
            git(&["update-ref", "refs/heads/feat/o", &other], shared);
        }
    }
}

fn why_for(kind: &str) -> &'static str {
    match kind {
        "retarget" => "goes into release now",
        _ => "somebody else pushed",
    }
}

#[tokio::test]
async fn test_names_and_numbers_of_agents_refer_to_nothing() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        for more in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let script = behave(|turn, office| async move {
                if turn.task.contract.objective.starts_with("Fix") {
                    office
                        .store
                        .transition(
                            &turn.task.id,
                            S::Cancelled,
                            "no",
                            Default::default(),
                        )
                        .unwrap();
                } else {
                    write(&turn, "codes.py", "x\n");
                }
                Ok(Answer::from(""))
            });
            let mut spec = OfficeSpec::new(vec![merge()])
                .behave(script)
                .task("a", json!({"objective": "Ask @max about #123"}));
            if more {
                spec = spec.task("b", json!({"objective": "Fix GH-7 for @eva"}));
            }
            let o = office(&mut config, &src, &shared, spec).await;
            settle(&o).await;
            let hub = o.hub();
            let pull = hub.pull().unwrap();
            let head = o.pulls.get(&o.job.id).unwrap().unwrap().head;
            let commits = git(&["log", "--format=%B", &head], &hub.folder);
            let message = pull.message.clone().unwrap_or_default();
            let before_review = message.split("Reviewed-by").next().unwrap_or("");
            let pattern = Regex::new(r"[@#]\w|GH-\d").unwrap();
            for text in [
                pull.title.as_str(),
                pull.body.as_str(),
                commits.as_str(),
                before_review,
            ] {
                assert!(!pattern.is_match(text), "{text}");
            }
            assert!(pull.body.contains("max"), "{}", pull.body);
            assert!(pull.body.contains("123"), "{}", pull.body);
            assert_eq!(pull.body.contains("eva"), more, "{}", pull.body);
        }
    })
    .await;
}

#[tokio::test]
async fn test_a_correction_next_to_a_key_is_not_sent() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        keep_a_key(&src);
        let mut config = settings();
        let script = behave(|turn, _office| async move {
            let fix = turn.task.contract.objective.starts_with("Guard");
            if fix {
                write(
                    &turn,
                    "cfg.py",
                    &format!("a = 2\nkey = '{}'\n", base::KEY),
                );
            } else {
                write(&turn, "add.py", "x\n");
            }
            Ok(Answer::from(""))
        });
        let answer = decision("merge_after_fixes", "fine", &[], &["Guard it"]);
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![answer]).behave(script)).await;
        let hub = o.hub();
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(
            pull.note.ends_with("these hold a key: cfg.py"),
            "{}",
            pull.note
        );
        assert!(!hub.pull().unwrap().merged);
        assert_eq!(hub.tip("feat/o"), pull.head);
        assert_eq!(pull.head, pull.judged);
    })
    .await;
}

#[tokio::test]
async fn test_a_key_in_the_history_is_not_sent() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        keep_a_key(&src);
        let mut config = settings();
        let script = behave(|turn, _office| async move {
            let first = turn.task.contract.objective == "a";
            write(
                &turn,
                "cfg.py",
                &format!("a = {}\nkey = '{}'\n", if first { 2 } else { 1 }, base::KEY),
            );
            write(
                &turn,
                &format!("{}.py", turn.task.contract.objective),
                "x\n",
            );
            Ok(Answer::from(""))
        });
        let o = office(
            &mut config,
            &src,
            &shared,
            OfficeSpec::new(vec![merge()])
                .behave(script)
                .task("a", json!({}))
                .task("b", json!(["a"])),
        )
        .await;
        let hub = o.hub();
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(
            pull.note.ends_with("these hold a key: cfg.py"),
            "{}",
            pull.note
        );
        assert!(hub.pull().is_none());
        assert_eq!(
            git(&["branch", "--format=%(refname:short)"], &hub.folder),
            "main"
        );
    })
    .await;
}

#[tokio::test]
async fn test_the_base_was_rewritten_on_github() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        let hub = o.hub();
        let new = git(&["commit-tree", "-m", "new", "main^{tree}"], &shared);
        git(&["update-ref", "refs/heads/main", &new], &shared);
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(
            pull.note.contains("not in main on GitHub any more"),
            "{}",
            pull.note
        );
        assert!(hub.pull().is_none());
    })
    .await;
}

#[tokio::test]
async fn test_the_last_look_is_right_before_the_branch_changes() {
    let _guard = office_serial().await;
    local(async {
        for name in ["push", "delete"] {
            for how in ["cancelled", "closed"] {
                remote::clear_hooks();
                let tmp = tempfile::tempdir().unwrap();
                let src = source(tmp.path());
                let shared = shared(tmp.path(), &src);
                let mut config = settings();
                let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
                let hub = o.hub();
                let inside = Rc::new(RefCell::new(Vec::<String>::new()));
                let weak = Rc::downgrade(&o);
                let seen = Rc::clone(&inside);
                let before = Rc::new(move || {
                    if let Some(o) = weak.upgrade() {
                        seen.borrow_mut().push(o.hub().tip("feat/o"));
                    }
                });
                let weak = Rc::downgrade(&o);
                let seen = Rc::clone(&inside);
                let mode = how.to_string();
                let after = Rc::new(move || {
                    if seen.borrow().is_empty() {
                        return;
                    }
                    if let Some(o) = weak.upgrade() {
                        if mode == "cancelled" {
                            o.store.cancel_job(&o.job.id, "no").unwrap();
                        } else {
                            *o.pulls.policies_hook.borrow_mut() =
                                Some(Rc::new(|_| vec![DataPolicy::LocalOnly]));
                        }
                    }
                });
                let hooks = if name == "push" {
                    remote::RemoteHooks {
                        push_before: Some(before),
                        address_after: Some(after),
                        ..Default::default()
                    }
                } else {
                    remote::RemoteHooks {
                        delete_before: Some(before),
                        address_after: Some(after),
                        ..Default::default()
                    }
                };
                remote::set_hooks(hooks);
                settle(&o).await;
                remote::clear_hooks();
                let recorded = inside.borrow().clone();
                assert_eq!(recorded.len(), 1, "{name} {how}");
                assert_eq!(hub.tip("feat/o"), recorded[0], "{name} {how}");
                let found = hub.pull();
                if name == "delete" {
                    assert!(!recorded[0].is_empty(), "{how}");
                    assert!(found.is_some_and(|pull| pull.merged), "{how}");
                } else {
                    assert!(found.is_none(), "{how}");
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_the_pull_request_changes_while_copilot_is_asked() {
    let _guard = office_serial().await;
    local(async {
        for which in ["retarget", "push"] {
            for state in [P::Working, P::Reviewing] {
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
                let weak = Rc::downgrade(&o);
                let shared_kind = shared.clone();
                let kind = which.to_string();
                hub.on_after(
                    "copilot_review",
                    Rc::new(move |_hub| {
                        if let Some(o) = weak.upgrade() {
                            let current = o
                                .pulls
                                .get(&o.job.id)
                                .unwrap()
                                .map(|pull| pull.state);
                            if current == Some(state) {
                                meanwhile(&kind, &o, &shared_kind);
                            }
                        }
                    }),
                );
                settle(&o).await;
                let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
                assert_eq!(pull.state, P::Person, "{which} {state:?}");
                assert!(pull.note.contains(why_for(which)), "{}", pull.note);
                assert!(judged(&o).is_empty(), "{which} {state:?}");
                assert_eq!(
                    hub.asked().contains(&"request_copilot".to_string()),
                    state == P::Reviewing,
                    "{which} {state:?}"
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn test_the_pull_request_changes_when_the_review_is_there() {
    let _guard = office_serial().await;
    local(async {
        for which in ["retarget", "push"] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
            let weak = Rc::downgrade(&o);
            let shared_kind = shared.clone();
            let kind = which.to_string();
            *o.pulls.shown_before.borrow_mut() = Some(Rc::new(move || {
                if let Some(o) = weak.upgrade() {
                    meanwhile(&kind, &o, &shared_kind);
                }
            }));
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert_eq!(pull.state, P::Person, "{which}");
            assert!(pull.note.contains(why_for(which)), "{}", pull.note);
            assert!(judged(&o).is_empty(), "{which}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_the_pull_request_changes_before_a_correction_is_sent() {
    let _guard = office_serial().await;
    local(async {
        for which in ["retarget", "push"] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let answer = decision("merge_after_fixes", "fine", &[], &["Guard it"]);
            let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![answer])).await;
            let hub = o.hub();
            let tips = Rc::new(RefCell::new(Vec::<String>::new()));
            let weak = Rc::downgrade(&o);
            let shared_kind = shared.clone();
            let kind = which.to_string();
            let saved = Rc::clone(&tips);
            *o.pulls.keys_before.borrow_mut() = Some(Rc::new(move || {
                if let Some(o) = weak.upgrade() {
                    if o.pulls
                        .get(&o.job.id)
                        .unwrap()
                        .map(|pull| pull.state)
                        == Some(P::Fixing)
                    {
                        meanwhile(&kind, &o, &shared_kind);
                        saved.borrow_mut().push(o.hub().tip("feat/o"));
                    }
                }
            }));
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert_eq!(pull.state, P::Person, "{which}");
            assert!(pull.note.contains(why_for(which)), "{}", pull.note);
            assert_eq!(hub.tip("feat/o"), tips.borrow()[0], "{which}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_what_a_person_does_during_the_checks() {
    let _guard = office_serial().await;
    local(async {
        for how in ["objection", "base"] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
            let hub = o.hub();
            let shared_how = shared.clone();
            let mode = how.to_string();
            hub.on_before(
                "checks",
                Rc::new(move |hub| {
                    if mode == "objection" {
                        hub.set_people(vec!["max".to_string()]);
                    } else {
                        let other = git(&["commit-tree", "-m", "new", "main^{tree}"], &shared_how);
                        git(&["update-ref", "refs/heads/main", &other], &shared_how);
                    }
                }),
            );
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert_eq!(pull.state, P::Person, "{how}");
            assert!(!hub.pull().unwrap().merged, "{how}");
            let expected = if how == "objection" {
                "max asked for changes"
            } else {
                "not in main on GitHub any more"
            };
            assert!(pull.note.contains(expected), "{}", pull.note);
        }
    })
    .await;
}

#[tokio::test]
async fn test_nobody_judges_corrections_without_knowing_what_was_asked() {
    let _guard = office_serial().await;
    local(async {
        for text in ["", "{"] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let shared = shared(tmp.path(), &src);
            let mut config = settings();
            let first = decision("show_fixes", "Unsafe", &[], &["Guard it"]);
            let o = office(
                &mut config,
                &src,
                &shared,
                OfficeSpec::new(vec![first, merge()]),
            )
            .await;
            let real = o.pulls.result.borrow().clone();
            let weak = Rc::downgrade(&o);
            let bad = text.to_string();
            o.pulls.set_result(Rc::new(move |id| {
                let fixing = weak.upgrade().is_some_and(|o| {
                    o.pulls
                        .get(&o.job.id)
                        .ok()
                        .flatten()
                        .is_some_and(|pull| pull.state == P::Fixing)
                });
                if fixing {
                    bad.clone()
                } else {
                    real(id)
                }
            }));
            settle(&o).await;
            let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
            assert_eq!(pull.state, P::Person, "{text}");
            assert_eq!(
                pull.note, "what the senior agent asked for before is lost",
                "{text}"
            );
            assert_eq!(judged(&o).len(), 1, "{text}");
        }
    })
    .await;
}

#[tokio::test]
async fn test_the_senior_sees_the_commit_that_was_sent() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let o = office(&mut config, &src, &shared, OfficeSpec::new(vec![merge()])).await;
        settle(&o).await;
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        let shown = o.pulls._shown(&o.job, &pull).await.unwrap();
        assert!(
            shown.text.contains("+++ b/add.py") || !pull.judged.is_empty()
        );
        let mut changed = pull.clone();
        changed.judged.clear();
        changed.head = o.job.base_commit.clone();
        assert_eq!(o.pulls._shown(&o.job, &changed).await.unwrap().text, "");
    })
    .await;
}

#[tokio::test]
async fn test_a_cancelled_job_sends_nothing() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        let mut config = settings();
        let script = behave(|turn, office| async move {
            office.store.cancel_job(&turn.job.id, "no").unwrap();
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
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert!(hub.asked().is_empty());
        assert_eq!(pull.state, P::Closed);
        assert_eq!(pull.note, "the job was cancelled");
    })
    .await;
}

#[tokio::test]
async fn test_a_job_that_is_cancelled_later_leaves_its_pull_request_to_the_person() {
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
            OfficeSpec::new(Vec::new()).copilot(true),
        )
        .await;
        let cancel_office = Rc::clone(&o);
        let cancel = async move {
            while !cancel_office
                .hub()
                .asked()
                .contains(&"copilot_review".to_string())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel_office
                .store
                .cancel_job(&cancel_office.job.id, "no")
                .unwrap();
        };
        let (_ended, ()) = tokio::join!(settle(&o), cancel);
        let pull = o.pulls.get(&o.job.id).unwrap().unwrap();
        assert_eq!(pull.state, P::Person);
        assert!(!o.hub().pull().unwrap().merged);
        assert!(judged(&o).is_empty());
    })
    .await;
}

#[tokio::test]
async fn test_only_the_branch_is_sent_and_only_if_nobody_was_faster() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let shared = shared(tmp.path(), &src);
        git(&["config", "push.followTags", "true"], &src);
        git(
            &[
                "-c",
                "user.name=u",
                "-c",
                "user.email=u@x",
                "tag",
                "-a",
                "private",
                "-m",
                "not for others",
            ],
            &src,
        );
        let old = git(&["rev-parse", "HEAD"], &src);
        let objects = src.join(".git/objects");
        let new = git(&["commit-tree", "-m", "new", "-p", &old, "HEAD^{tree}"], &src);
        let nothing = || Ok::<(), String>(());
        remote::push(&src, REPO, &objects, &old, "feat/a", "", nothing)
            .await
            .unwrap();
        for before in ["", new.as_str()] {
            let error = remote::push(&src, REPO, &objects, &new, "feat/a", before, nothing)
                .await
                .unwrap_err();
            assert!(
                matches!(
                    error,
                    remote::RemoteError::Workspace(WorkspaceError::Git(_))
                ),
                "{error}"
            );
            assert_eq!(remote::tip(&src, REPO, "feat/a").await.unwrap(), old);
        }
        remote::push(&src, REPO, &objects, &new, "feat/a", &old, nothing)
            .await
            .unwrap();
        assert_eq!(remote::tip(&src, REPO, "feat/a").await.unwrap(), new);
        assert!(!git(&["tag"], &shared).contains("private"));
        let error = remote::delete(&src, REPO, "feat/a", &old, nothing)
            .await
            .unwrap_err();
        assert!(
            matches!(
                error,
                remote::RemoteError::Workspace(WorkspaceError::Git(_))
            ),
            "{error}"
        );
        assert_eq!(remote::tip(&src, REPO, "feat/a").await.unwrap(), new);
        remote::delete(&src, REPO, "feat/a", &new, nothing)
            .await
            .unwrap();
        assert_eq!(remote::tip(&src, REPO, "feat/a").await.unwrap(), "");
    })
    .await;
}

#[tokio::test]
async fn test_a_repository_around_the_project_is_never_used() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let _shared = shared(tmp.path(), &src);
        git(&["init", "-q", "-b", "main"], tmp.path());
        git(
            &["remote", "add", "origin", &format!("git@github.com:{REPO}.git")],
            tmp.path(),
        );
        assert_eq!(remote::tip(&src, REPO, "feat/a").await.unwrap(), "");
        fs::rename(src.join(".git"), tmp.path().join("lost")).unwrap();
        let error = remote::tip(&src, REPO, "feat/a").await.unwrap_err();
        assert!(matches!(error, WorkspaceError::Source(_)), "{error}");
        assert!(
            error.to_string().contains("not a git repository any more"),
            "{error}"
        );
    })
    .await;
}

#[tokio::test]
async fn test_where_the_pull_request_goes() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let _shared = shared(tmp.path(), &src);
        assert_eq!(
            remote::origin(&src).await.unwrap(),
            remote::Origin {
                repository: REPO.to_string(),
                base: "main".to_string(),
            }
        );
        for (address, why) in [
            ("https://example.org/a/b", "not on github"),
            (
                &format!("https://lea:secret@github.com/{REPO}"),
                "contains a login",
            ),
        ] {
            git(&["remote", "set-url", "origin", address], &src);
            let error = remote::origin(&src).await.unwrap_err().to_string();
            assert!(error.contains(why), "{address}: {error}");
            assert!(!error.contains("secret"), "{address}: {error}");
        }
        git(&["remote", "remove", "origin"], &src);
        let error = remote::origin(&src).await.unwrap_err().to_string();
        assert!(error.contains("no remote"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn test_an_address_that_leads_somewhere_else() {
    let _guard = office_serial().await;
    local(async {
        for rule in ["insteadOf", "pushInsteadOf"] {
            remote::clear_hooks();
            let tmp = tempfile::tempdir().unwrap();
            let src = source(tmp.path());
            let _shared = shared(tmp.path(), &src);
            let key = format!("url./elsewhere/.{rule}");
            git(&["config", &key, "git@github.com:"], &src);
            let error = remote::origin(&src).await.unwrap_err().to_string();
            assert!(
                error.contains("not on github") || error.contains("by another one"),
                "{rule}: {error}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_an_address_that_leads_somewhere_else_the_second_time() {
    let _guard = office_serial().await;
    local(async {
        remote::clear_hooks();
        let tmp = tempfile::tempdir().unwrap();
        let src = source(tmp.path());
        let _shared = shared(tmp.path(), &src);
        git(
            &[
                "config",
                "remote.origin.pushurl",
                &format!("git@github.com:{REPO}.git"),
            ],
            &src,
        );
        assert_eq!(remote::origin(&src).await.unwrap().repository, REPO);
        git(
            &[
                "config",
                "url./elsewhere/.pushInsteadOf",
                "git@github.com:",
            ],
            &src,
        );
        let error = remote::origin(&src).await.unwrap_err().to_string();
        assert!(error.contains("by another one"), "{error}");
        git(
            &["config", "--unset", "url./elsewhere/.pushInsteadOf"],
            &src,
        );
        git(
            &[
                "config",
                "remote.origin.pushurl",
                &format!("gh:{REPO}.git"),
            ],
            &src,
        );
        git(
            &[
                "config",
                "url.git@github.com:.insteadOf",
                "gh:",
            ],
            &src,
        );
        assert_eq!(remote::origin(&src).await.unwrap().repository, REPO);
        git(
            &[
                "config",
                "url./elsewhere/.insteadOf",
                "git@github.com:",
            ],
            &src,
        );
        let error = remote::origin(&src).await.unwrap_err().to_string();
        assert!(error.contains("by another one"), "{error}");
        git(
            &["config", "--add", "remote.origin.pushurl", "/backup"],
            &src,
        );
        let error = remote::origin(&src).await.unwrap_err().to_string();
        assert!(error.contains("2 addresses"), "{error}");
    })
    .await;
}

#[test]
fn test_addresses_of_github() {
    for (address, found) in [
        ("git@github.com:lea/shop.git", Some(REPO)),
        ("ssh://git@github.com/lea/shop", Some(REPO)),
        ("ssh://git@ssh.github.com:443/lea/shop.git", Some(REPO)),
        (
            "https://lea:secret@github.com/lea/shop.git/",
            Some(REPO),
        ),
        ("https://github.com.evil.org/lea/shop", None),
        ("https://evil.org/github.com/lea/shop", None),
        ("git@github.com:lea/shop/more", None),
    ] {
        assert_eq!(remote::GITHUB(address).as_deref(), found, "{address}");
    }
}

