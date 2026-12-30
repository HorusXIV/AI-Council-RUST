mod common;

use std::fs::{self, File};
use std::os::unix::net::UnixDatagram;
use std::time::Duration;

use ai_council::orchestrator::office::OfficeError;
use ai_council::orchestrator::office::run::{OfficeLock, isolate};
use common::fake_office::office_root;
use nix::fcntl::{Flock, FlockArg};
use tokio::sync::Notify;
use tokio::time::timeout;

#[tokio::test]
async fn only_one_orchestrator() {
    let root = office_root();
    let lock = OfficeLock::acquire(root.path()).unwrap();
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    let listener = lock.listen().unwrap();
    let path = root.path().join("state/wake.sock");
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    let sender = UnixDatagram::unbound().unwrap();
    sender.send_to(b"1", &path).unwrap();
    let wake = Notify::new();
    timeout(Duration::from_secs(1), listener.sleep(&wake, 60.0, None))
        .await.unwrap().unwrap();
    drop(listener);
    assert!(!path.exists());
    let _again = OfficeLock::acquire(root.path()).unwrap();
}

#[test]
fn respects_an_existing_flock_before_recovery() {
    let root = office_root();
    let path = root.path().join("state/orchestrator.lock");
    let file = File::create(&path).unwrap();
    let external = Flock::lock(file, FlockArg::LockExclusiveNonblock).unwrap();
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    drop(external);
    let office = OfficeLock::acquire(root.path()).unwrap();
    let other = File::open(&path).unwrap();
    assert!(Flock::lock(other, FlockArg::LockExclusiveNonblock).is_err());
    drop(office);
    assert!(path.exists());
}

#[tokio::test]
async fn a_stale_wake_socket_is_replaced_after_a_crash() {
    let root = office_root();
    let path = root.path().join("state/wake.sock");
    drop(UnixDatagram::bind(&path).unwrap());
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    let sender = UnixDatagram::unbound().unwrap();
    sender.send_to(b"1", &path).unwrap();
    timeout(Duration::from_secs(1), listener.sleep(&Notify::new(), 60.0, None))
        .await.unwrap().unwrap();
    drop(listener);
    assert!(!path.exists());
}

#[tokio::test]
async fn listener_does_not_remove_an_unrelated_file() {
    let root = office_root();
    let path = root.path().join("state/wake.sock");
    fs::write(&path, "keep").unwrap();
    assert!(OfficeLock::acquire(root.path()).unwrap().listen().is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "keep");
    fs::remove_file(&path).unwrap();
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, "replacement").unwrap();
    drop(listener);
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
}

#[tokio::test]
async fn an_internal_wakeup_is_not_lost_before_sleep() {
    let root = office_root();
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    let wake = Notify::new();
    wake.notify_one();
    timeout(Duration::from_secs(1), listener.sleep(&wake, 60.0, None))
        .await.unwrap().unwrap();
    timeout(Duration::from_secs(1), listener.sleep(&wake, 60.0, Some(0.0)))
        .await.unwrap().unwrap();
}

#[tokio::test]
async fn dropping_a_running_future_releases_its_lock_and_socket() {
    let root = office_root();
    let listener = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
    let run = tokio::spawn(async move {
        listener.sleep(&Notify::new(), 60.0, None).await
    });
    tokio::task::yield_now().await;
    assert!(matches!(OfficeLock::acquire(root.path()), Err(OfficeError::AlreadyRunning(_))));
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert!(!root.path().join("state/wake.sock").exists());
    let _again = OfficeLock::acquire(root.path()).unwrap().listen().unwrap();
}

#[tokio::test]
async fn one_panicking_local_future_does_not_stop_its_colleague() {
    tokio::task::LocalSet::new().run_until(async {
        let broken = tokio::task::spawn_local(isolate::<()>(async {
            tokio::task::yield_now().await;
            panic!("bug");
        }));
        let other = tokio::task::spawn_local(isolate(async {
            tokio::task::yield_now().await;
            Ok(42)
        }));
        assert_eq!(broken.await.unwrap().unwrap_err().to_string(), "bug");
        assert_eq!(other.await.unwrap().unwrap(), 42);
        let error = isolate::<()>(async { Err(OfficeError::Invalid("bad turn".into())) }).await;
        assert_eq!(error.unwrap_err().to_string(), "bad turn");
    }).await;
}
