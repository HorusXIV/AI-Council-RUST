use std::fs;
use std::path::Path;

use ai_council::documents::library::{Document, Entry, Library, LibraryError, Source};
use rusqlite::Connection;
use serde_json::{Value, json};

fn entry(number: i64, text: &str, source: Source) -> Entry {
    Entry {
        number,
        source,
        text: text.to_string(),
    }
}

fn fixture(path: &Path) -> Library {
    let made = Library::new(path).unwrap();
    made.add(
        "a",
        "report.pdf",
        &[
            entry(1, "The office finished 42 tasks.", Source::Native),
            entry(3, "Zürich has café tables", Source::Ocr),
        ],
    )
    .unwrap();
    made.add(
        "b",
        "a plan.pdf",
        &[
            entry(
                1,
                "Tasks for the office: write, test, write again.",
                Source::Native,
            ),
            entry(2, "", Source::None),
        ],
    )
    .unwrap();
    made
}

fn found(library: &Library, words: &str, limit: Option<i64>, any_word: bool) -> Vec<(String, i64)> {
    let mut hits: Vec<(String, i64)> = library
        .search(words, limit, any_word)
        .unwrap()
        .into_iter()
        .map(|hit| (hit.document, hit.page))
        .collect();
    hits.sort();
    hits
}

#[test]
fn test_what_is_there() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("documents.db");
    let library = fixture(&path);
    let documents = vec![
        Document {
            id: "b".to_string(),
            name: "a plan.pdf".to_string(),
            pages: 2,
        },
        Document {
            id: "a".to_string(),
            name: "report.pdf".to_string(),
            pages: 2,
        },
    ];
    assert_eq!(library.documents().unwrap(), documents);
    let entries_a: Vec<(i64, Source)> = library
        .entries("a")
        .unwrap()
        .into_iter()
        .map(|entry| (entry.number, entry.source))
        .collect();
    assert_eq!(entries_a, vec![(1, Source::Native), (3, Source::Ocr)]);
    assert_eq!(library.entries("b").unwrap()[1].text, "");
    assert!(matches!(
        library.entries("c"),
        Err(LibraryError::NotFound(_))
    ));
    library.close().unwrap();
    let again = Library::new(&path).unwrap();
    assert_eq!(again.documents().unwrap(), documents);
    again.close().unwrap();
}

#[test]
fn test_search() {
    let tmp = tempfile::tempdir().unwrap();
    let library = fixture(&tmp.path().join("documents.db"));
    let cases: &[(&str, &[(&str, i64)])] = &[
        ("office", &[("a", 1), ("b", 1)]),
        ("OFFICE tasks", &[("a", 1), ("b", 1)]),
        ("office 42", &[("a", 1)]),
        ("off", &[("a", 1), ("b", 1)]),
        ("off tasks", &[]),
        ("zurich cafe", &[("a", 3)]),
        ("nothing", &[]),
        ("", &[]),
        ("  -*\"' ", &[]),
        ("\"office", &[("a", 1), ("b", 1)]),
        ("office: tasks*", &[("a", 1), ("b", 1)]),
        ("write-test", &[("b", 1)]),
        ("office AND tasks", &[]),
        ("NOT office", &[]),
        ("text:office", &[]),
        ("(office OR nothing)", &[]),
        ("NEAR(office tasks)", &[]),
    ];
    for (words, pages) in cases {
        let expected: Vec<(String, i64)> = pages
            .iter()
            .map(|(document, page)| ((*document).to_string(), *page))
            .collect();
        assert_eq!(
            found(&library, words, None, false),
            expected,
            "words {words:?}"
        );
    }
}

#[test]
fn test_the_best_comes_first() {
    let tmp = tempfile::tempdir().unwrap();
    let library = fixture(&tmp.path().join("documents.db"));
    library
        .add(
            "c",
            "c.pdf",
            &[
                entry(1, &"write ".repeat(5), Source::Native),
                entry(
                    2,
                    &"write once in a long text about something else ".repeat(3),
                    Source::Native,
                ),
            ],
        )
        .unwrap();
    let hits = library.search("write", None, false).unwrap();
    let best = &hits[0];
    assert_eq!((best.document.as_str(), best.page), ("c", 1));
    assert_eq!(library.search("write", Some(1), false).unwrap().len(), 1);
}

#[test]
fn test_a_hit_says_where_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let library = fixture(&tmp.path().join("documents.db"));
    let text = format!(
        "{}the needle\nis here {}",
        "before\n".repeat(100),
        "after ".repeat(100)
    );
    library
        .add("d", "long.pdf", &[entry(7, &text, Source::Ocr)])
        .unwrap();
    let hits = library.search("needle", None, false).unwrap();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(
        (
            hit.document.as_str(),
            hit.name.as_str(),
            hit.page,
            hit.source
        ),
        ("d", "long.pdf", 7, Source::Ocr)
    );
    assert!(hit.snippet.contains("**needle**"));
    assert!(!hit.snippet.contains('\n'));
    assert!(hit.snippet.split_whitespace().count() < 30);
}

#[test]
fn test_replaced_and_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let library = fixture(&tmp.path().join("documents.db"));
    library
        .add("a", "new.pdf", &[entry(1, "something new", Source::Native)])
        .unwrap();
    assert_eq!(found(&library, "42", None, false), Vec::new());
    assert_eq!(
        found(&library, "new", None, false),
        vec![("a".to_string(), 1)]
    );
    assert_eq!(library.entries("a").unwrap().len(), 1);
    library.remove("a").unwrap();
    library.remove("unknown").unwrap();
    assert_eq!(found(&library, "new", None, false), Vec::new());
    let ids: Vec<String> = library
        .documents()
        .unwrap()
        .into_iter()
        .map(|document| document.id)
        .collect();
    assert_eq!(ids, vec!["b".to_string()]);
}

#[test]
fn test_all_or_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let library = fixture(&tmp.path().join("documents.db"));
    let result = library.add(
        "a",
        "new.pdf",
        &[
            entry(1, "one", Source::Native),
            entry(1, "two", Source::Native),
        ],
    );
    assert!(result.is_err());
    assert_eq!(
        found(&library, "42", None, false),
        vec![("a".to_string(), 1)]
    );
    assert_eq!(library.documents().unwrap()[1].name, "report.pdf");
}

#[test]
fn test_any_word_is_enough_for_a_question() {
    let tmp = tempfile::tempdir().unwrap();
    let library = fixture(&tmp.path().join("documents.db"));
    let any_of = |words: &str| found(&library, words, None, true);
    assert_eq!(
        any_of("How many tasks were finished by the office?"),
        vec![("a".to_string(), 1), ("b".to_string(), 1)]
    );
    assert_eq!(
        any_of("cafe 42"),
        vec![("a".to_string(), 1), ("a".to_string(), 3)]
    );
    assert_eq!(any_of("off nothing"), Vec::new());
    assert_eq!(any_of("?!"), Vec::new());
    assert_eq!(
        library.search("finished tasks", None, true).unwrap()[0].document,
        "a"
    );
}

fn schema_rows(path: &Path) -> Value {
    let connection = Connection::open(path).unwrap();
    let mut statement = connection
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")
        .unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok(json!({
                "type": row.get::<_, String>(0)?,
                "name": row.get::<_, String>(1)?,
                "tbl_name": row.get::<_, String>(2)?,
                "sql": row.get::<_, Option<String>>(3)?,
            }))
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    Value::Array(rows)
}

#[test]
fn test_stored_layout_matches_reference() {
    let expected: Value =
        serde_json::from_str(include_str!("fixtures/documents/reference.json")).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let fresh_path = folder.path().join("fresh.db");
    let fresh = Library::new(&fresh_path).unwrap();
    fresh.close().unwrap();
    assert_eq!(schema_rows(&fresh_path), expected["sqlite_master"].clone());

    let reference = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("documents")
        .join("reference.db");
    let copy = folder.path().join("reference.db");
    fs::copy(&reference, &copy).unwrap();
    let library = Library::new(&copy).unwrap();
    let documents: Vec<Value> = library
        .documents()
        .unwrap()
        .into_iter()
        .map(|document| json!({"id": document.id, "name": document.name, "pages": document.pages}))
        .collect();
    assert_eq!(Value::Array(documents), expected["documents"]);
    assert_eq!(
        found(&library, "office", None, false),
        vec![("a".to_string(), 1), ("b".to_string(), 1)]
    );
    assert_eq!(
        found(&library, "zurich cafe", None, false),
        vec![("a".to_string(), 3)]
    );
    library.close().unwrap();
}
