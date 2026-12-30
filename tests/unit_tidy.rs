mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::rc::Rc;

use ai_council::db::{Database, EventAt};
use ai_council::models::{JobState, PullState, now};
use ai_council::orchestrator::store::TaskStore;
use ai_council::orchestrator::tidy::tidy_up;
use common::base;
use serde_json::json;

const DAY: f64 = 86400.0;

/// `left(state, days=10, ...)`: a job that ended, with everything it leaves.
#[allow(clippy::too_many_arguments)]
fn left(
    tmp: &Path,
    db: &Rc<Database>,
    store: &TaskStore,
    state: JobState,
    days: f64,
    result: bool,
    delivered: bool,
    pull: Option<PullState>,
) -> String {
    let job = base::make_job(store, ai_council::models::DataPolicy::ExternalAllowed, true, "/src/repo");
    let ids = base::add(store, &job, &["a"], &[]).unwrap();
    let task = ids["a"].clone();
    for folder in [tmp.join("trees").join(&job.id).join("repo.git"), tmp.join("homes").join(&task).join("ada")] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(
        tmp.join("trees").join(&job.id).join("repo.git").join("file"),
        "x",
    )
    .unwrap();
    fs::write(
        tmp.join("homes")
            .join(&task)
            .join("ada")
            .join("file"),
        "x",
    )
    .unwrap();
    if result {
        db.event(
            "job.merged",
            EventAt {
                job: Some(job.id.clone()),
                task: Some(task.clone()),
                agent: None,
            },
            json!({"commit": "c", "head": "h"}),
        )
        .unwrap();
    }
    if delivered {
        db.event(
            "job.delivered",
            EventAt {
                job: Some(job.id.clone()),
                task: None,
                agent: None,
            },
            json!({"branch": "feat/a"}),
        )
        .unwrap();
    }
    if let Some(pull) = pull {
        db.execute(
            "INSERT INTO pull_requests (job_id, repository, base, branch, head, number, url, title, state, note, since, next_look, failures, task_id, asked, review, judged, rounds, again) VALUES (?, 'lea/shop', 'main', '', '', NULL, '', '', ?, '', 0, 0, 0, NULL, 0, '', '', 0, 0)",
            &[&job.id, &pull.as_str()],
        )
        .unwrap();
    }
    if state != JobState::Active {
        store.set_job_state(&job.id, state).unwrap();
    }
    let at = now() - days * DAY;
    db.execute("UPDATE events SET at = ? WHERE job_id = ?", &[&at, &job.id])
        .unwrap();
    job.id
}

fn tidy(tmp: &Path, db: &Rc<Database>) -> Vec<String> {
    tidy_up(
        db,
        &tmp.join("trees"),
        &tmp.join("homes"),
        now() - 5.0 * DAY,
    )
    .unwrap()
}

#[test]
fn test_only_what_is_over_and_safe_is_removed() {
    struct Case {
        delivered: bool,
        days: f64,
        result: bool,
        state: JobState,
        pull: Option<PullState>,
        goes: bool,
    }
    let cases = [
        (
            Case {
                delivered: true,
                days: 10.0,
                result: true,
                state: JobState::Finished,
                pull: None,
                goes: true,
            },
            true,
        ),
        (
            Case {
                delivered: true,
                days: 4.0,
                result: true,
                state: JobState::Finished,
                pull: None,
                goes: false,
            },
            false,
        ),
        (
            Case {
                delivered: false,
                days: 10.0,
                result: true,
                state: JobState::Finished,
                pull: None,
                goes: false,
            },
            false, // nobody has taken the result yet
        ),
        (
            Case {
                delivered: false,
                days: 10.0,
                result: false,
                state: JobState::Finished,
                pull: None,
                goes: true,
            },
            true,
        ),
        (
            Case {
                delivered: false,
                days: 10.0,
                result: true,
                state: JobState::Cancelled,
                pull: None,
                goes: true,
            },
            true,
        ),
        (
            Case {
                delivered: true,
                days: 10.0,
                result: true,
                state: JobState::Active,
                pull: None,
                goes: false,
            },
            false,
        ),
        (
            Case {
                delivered: false,
                days: 10.0,
                result: false,
                state: JobState::Paused,
                pull: None,
                goes: false,
            },
            false,
        ),
        (
            Case {
                delivered: false,
                days: 10.0,
                result: true,
                state: JobState::Finished,
                pull: Some(PullState::Merged),
                goes: true,
            },
            true,
        ),
        (
            Case {
                delivered: false,
                days: 10.0,
                result: true,
                state: JobState::Finished,
                pull: Some(PullState::Closed),
                goes: true,
            },
            true,
        ),
        (
            Case {
                delivered: false,
                days: 10.0,
                result: true,
                state: JobState::Finished,
                pull: Some(PullState::Person),
                goes: false,
            },
            false,
        ),
    ];
    for (case, goes) in cases {
        assert_eq!(case.goes, goes);
        let tmp = tempfile::tempdir().unwrap();
        let (_folder, db) = base::db();
        let store = base::store(&db);
        let job = left(
            tmp.path(),
            &db,
            &store,
            case.state,
            case.days,
            case.result,
            case.delivered,
            case.pull,
        );
        assert_eq!(tidy(tmp.path(), &db), if goes { vec![job.clone()] } else { Vec::new() });
        assert_eq!(
            tmp.path().join("trees").join(&job).exists(),
            !goes
        );
        assert_eq!(
            fs::read_dir(tmp.path().join("homes")).unwrap().count() > 0,
            !goes
        );
        assert_eq!(tidy(tmp.path(), &db), Vec::<String>::new(), "nothing is left to do");
        assert_eq!(
            db.value::<i64>(
                "SELECT count(*) FROM events WHERE kind = 'job.tidied'",
                &[]
            )
            .unwrap(),
            Some(if goes { 1 } else { 0 })
        );
    }
}

#[test]
fn test_what_an_agent_locked_or_linked() {
    let tmp = tempfile::tempdir().unwrap();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = left(
        tmp.path(),
        &db,
        &store,
        JobState::Finished,
        10.0,
        true,
        true,
        None,
    );
    let own = tmp.path().join("own");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("precious"), "x").unwrap();
    let locked = tmp.path().join("trees").join(&job).join("t").join("locked");
    fs::create_dir_all(locked.join("in")).unwrap();
    fs::write(locked.join("in").join("file"), "x").unwrap();
    symlink(&own, locked.join("link")).unwrap();
    fs::set_permissions(locked.join("in").join("file"), fs::Permissions::from_mode(0)).unwrap();
    fs::set_permissions(locked.join("in"), fs::Permissions::from_mode(0)).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    assert_eq!(tidy(tmp.path(), &db), vec![job]);
    assert_eq!(fs::read_dir(tmp.path().join("trees")).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(own.join("precious")).unwrap(), "x");
}

#[test]
fn test_a_folder_that_cannot_be_checked_leaves_the_job_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = left(
        tmp.path(),
        &db,
        &store,
        JobState::Finished,
        10.0,
        true,
        true,
        None,
    );
    fs::remove_dir_all(tmp.path().join("trees")).unwrap();
    fs::write(tmp.path().join("trees"), "not a folder").unwrap();
    assert_eq!(tidy(tmp.path(), &db), Vec::<String>::new());
    assert!(fs::read_dir(tmp.path().join("homes")).unwrap().count() > 0);
    assert_eq!(
        db.value::<i64>(
            "SELECT count(*) FROM events WHERE job_id = ? AND kind = 'job.tidied'",
            &[&job]
        )
        .unwrap(),
        Some(0)
    );
}

#[test]
fn test_a_folder_that_is_a_link_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let job = left(
        tmp.path(),
        &db,
        &store,
        JobState::Finished,
        10.0,
        true,
        true,
        None,
    );
    let own = tmp.path().join("own");
    fs::rename(tmp.path().join("trees").join(&job), &own).unwrap();
    symlink(&own, tmp.path().join("trees").join(&job)).unwrap();
    tidy(tmp.path(), &db);
    assert!(own.join("repo.git").join("file").exists());
}
