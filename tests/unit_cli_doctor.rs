mod common;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::sync::Mutex;

use ai_council::cli::doctor::{Check, examine};
use ai_council::cli::documents;
use ai_council::config::{OrderedMap, Settings};
use ai_council::db::Database;
use ai_council::documents::library::{Entry, Source};
use ai_council::models::parse;
use common::base;
use serde_json::json;
use tempfile::TempDir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct IsolatedEnv {
    path: Option<OsString>,
    home: Option<OsString>,
}

impl IsolatedEnv {
    fn new(root: &std::path::Path) -> Self {
        let path = env::var_os("PATH");
        let home = env::var_os("HOME");
        let empty = root.join("empty-bin");
        fs::create_dir_all(&empty).expect("create empty bin folder");
        // SAFETY: callers hold ENV_LOCK, so no other test in this binary reads or writes these variables.
        unsafe {
            env::set_var("PATH", &empty);
            env::set_var("HOME", root);
        }
        Self { path, home }
    }
}

impl Drop for IsolatedEnv {
    fn drop(&mut self) {
        // SAFETY: callers hold ENV_LOCK while this guard is alive.
        unsafe {
            match &self.path {
                Some(value) => env::set_var("PATH", value),
                None => env::remove_var("PATH"),
            }
            match &self.home {
                Some(value) => env::set_var("HOME", value),
                None => env::remove_var("HOME"),
            }
        }
    }
}

fn fixture() -> (TempDir, Settings, Database) {
    let (root, mut settings) = base::settings_fixture();
    fs::create_dir_all(settings.state()).expect("create state folder");
    let db = Database::open(&settings.database()).expect("open database");
    settings.providers = OrderedMap::new();
    (root, settings, db)
}

fn check<'a>(checks: &'a [Check], name: &str) -> &'a Check {
    checks
        .iter()
        .find(|found| found.name == name)
        .unwrap_or_else(|| panic!("no check named {name}: {checks:?}"))
}

#[tokio::test]
async fn test_missing_programs() {
    let (root, mut settings, db) = fixture();
    let provider = parse(json!({"kind": "claude", "reach": "external"})).expect("provider");
    settings.providers.insert("claude".to_string(), provider);

    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _env = IsolatedEnv::new(root.path());
    let checks = examine(&settings, &db).await.expect("examine");

    let opencode = check(&checks, "OpenCode");
    assert!(!opencode.ok);
    assert_eq!(opencode.detail, "not installed");

    let written = check(&checks, "claude");
    assert!(!written.ok);
    assert!(
        written.detail.contains("claude is not installed"),
        "{}",
        written.detail
    );
    assert!(
        written.detail.contains("the office is not logged in"),
        "{}",
        written.detail
    );
    assert_eq!(
        if checks.iter().all(|found| found.ok) {
            0
        } else {
            1
        },
        1
    );
}

#[tokio::test]
async fn test_a_missing_key_file() {
    let (root, mut settings, db) = fixture();
    let key = root.path().join("keys").join("planet-express.key");
    let provider = parse(json!({
        "kind": "mock",
        "reach": "fhnw",
        "api_key_file": key.to_string_lossy(),
    }))
    .expect("provider");
    settings
        .providers
        .insert("planet-express".to_string(), provider);

    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _env = IsolatedEnv::new(root.path());
    let checks = examine(&settings, &db).await.expect("examine");

    let found = check(&checks, "planet-express key");
    assert!(!found.ok);
    assert_eq!(found.detail, format!("{} does not exist", key.display()));
    assert!(!key.exists());
}

#[tokio::test]
async fn test_an_office_without_documents() {
    let (root, settings, db) = fixture();

    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _env = IsolatedEnv::new(root.path());
    let checks = examine(&settings, &db).await.expect("examine");
    drop(_env);
    drop(_lock);

    let office = check(&checks, "office");
    assert!(office.ok);
    assert_eq!(office.detail, "closed");
    assert!(!checks.iter().any(|found| found.name.contains("document")));
    assert!(!root.path().join("state").join("documents.db").exists());

    let mut out = Vec::new();
    assert_eq!(
        documents::find(&settings, &mut out, "anything", 10).expect("find"),
        1
    );
    assert_eq!(String::from_utf8(out).unwrap(), "Nothing found.\n");
    assert!(documents::known(&settings).expect("known").is_empty());

    let mut out = Vec::new();
    assert_eq!(
        documents::show(&settings, &mut out, None, None, false).expect("show"),
        0
    );
    let table = String::from_utf8(out).unwrap();
    for heading in ["id", "document", "pages"] {
        assert!(table.contains(heading), "{table}");
    }
}

#[test]
fn test_clean_keeps_only_printable_and_line_feeds() {
    assert_eq!(documents::clean("a\tb\x1b[31mc\r\n\u{a0}"), "a b [31mc \n ");
}

#[test]
fn test_library_commands_show_and_find_pages() {
    let (_root, settings, _db) = fixture();
    let shelf = documents::library(&settings).expect("library");
    shelf
        .add(
            "d1",
            "report.pdf",
            &[
                Entry {
                    number: 1,
                    source: Source::Native,
                    text: "the needle is here".to_string(),
                },
                Entry {
                    number: 2,
                    source: Source::Ocr,
                    text: "scanned needle".to_string(),
                },
            ],
        )
        .expect("add document");
    shelf.close().expect("close");

    assert_eq!(
        documents::known(&settings).expect("known"),
        ["d1".to_string()].into_iter().collect()
    );
    let mut out = Vec::new();
    assert_eq!(
        documents::find(&settings, &mut out, "needle", 10).expect("find"),
        0
    );
    let found = String::from_utf8(out).unwrap();
    assert!(
        found.contains("report.pdf, page 2 (read from a picture)  d1"),
        "{found}"
    );
    assert!(found.contains("report.pdf, page 1  d1"), "{found}");

    let mut out = Vec::new();
    documents::show(&settings, &mut out, Some("d1"), Some(2), false).expect("show");
    let shown = String::from_utf8(out).unwrap();
    assert!(shown.contains("--- page 2, read from a picture"), "{shown}");
    assert!(shown.contains("scanned needle"), "{shown}");
    assert!(!shown.contains("the needle is here"), "{shown}");

    let mut out = Vec::new();
    assert_eq!(
        documents::show(&settings, &mut out, Some("d1"), None, true).expect("remove"),
        0
    );
    assert!(!documents::known(&settings).expect("known").contains("d1"));
}
