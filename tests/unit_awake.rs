use std::fs;
use std::path::Path;
use std::sync::{Mutex, Once};
use std::time::Duration;

use ai_council::compat::shell_quote;
use ai_council::orchestrator::awake::{Awake, on_mains};

static RECORDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOGGER: Capture = Capture;
static INIT: Once = Once::new();

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            RECORDS.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn start_capture() {
    INIT.call_once(|| {
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Warn);
    });
    RECORDS.lock().unwrap().clear();
}

fn warnings() -> Vec<String> {
    RECORDS.lock().unwrap().clone()
}

fn supply(folder: &Path, name: &str, kind: &str, online: Option<&str>) {
    let dir = folder.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("type"), format!("{kind}\n")).unwrap();
    if let Some(online) = online {
        fs::write(dir.join("online"), format!("{online}\n")).unwrap();
    }
}

fn notes(folder: &Path) -> Vec<String> {
    fs::read_to_string(folder.join("notes"))
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn note_command(folder: &Path) -> Vec<String> {
    let file = folder.join("notes");
    fs::write(&file, "").unwrap();
    let quoted = shell_quote(&file.to_string_lossy());
    vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("echo held >> {quoted}; cat; echo released >> {quoted}"),
    ]
}

#[test]
fn test_mains_or_battery() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(on_mains(tmp.path()).unwrap());
    assert!(on_mains(&tmp.path().join("none")).unwrap());
    supply(tmp.path(), "BAT0", "Battery", None);
    supply(tmp.path(), "USB", "USB", Some("0"));
    assert!(on_mains(tmp.path()).unwrap(), "it does not say");
    supply(tmp.path(), "AC", "Mains", Some("0"));
    assert!(!on_mains(tmp.path()).unwrap());
    fs::write(tmp.path().join("AC").join("online"), "1\n").unwrap();
    assert!(on_mains(tmp.path()).unwrap());
}

#[tokio::test]
async fn test_the_lock_is_taken_once_and_released() {
    let tmp = tempfile::tempdir().unwrap();
    let mut computer = Awake::new();
    computer.hold = note_command(tmp.path());
    computer.keep(false).await.unwrap();
    assert!(!computer.held() && notes(tmp.path()).is_empty());
    computer.keep(true).await.unwrap();
    computer.keep(true).await.unwrap();
    assert!(computer.held());
    computer.keep(false).await.unwrap();
    assert!(!computer.held() && notes(tmp.path()) == ["held", "released"]);
    computer.keep(true).await.unwrap();
    computer.keep(false).await.unwrap();
    assert!(
        notes(tmp.path())
            == [
                "held".to_string(),
                "released".to_string(),
                "held".to_string(),
                "released".to_string()
            ]
    );
}

#[tokio::test]
async fn test_a_computer_that_cannot_do_it_is_asked_only_once() {
    for command in [vec!["no-such-program".to_string()], vec!["false".to_string()]] {
        start_capture();
        let mut computer = Awake::new();
        computer.hold = command;
        for _ in 0..3 {
            computer.keep(true).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        computer.keep(false).await.unwrap();
        assert!(!computer.held());
        assert!(!computer.possible);
        assert_eq!(warnings().len(), 1);
    }
}
