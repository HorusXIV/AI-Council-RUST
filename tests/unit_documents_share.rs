use std::fs;

use ai_council::documents::library::{Entry, Library, LibraryError, Source};
use ai_council::documents::share::{ShareError, hand_out, note, note_with_max};
use tempfile::TempDir;

fn make_library() -> Library {
    let made = Library::new(":memory:").unwrap();
    let pages = [
        ("native", "Hello\n\tworld"),
        ("ocr", "from\x1b[31m a scan"),
        ("none", ""),
    ];
    let entries: Vec<Entry> = pages
        .iter()
        .enumerate()
        .map(|(index, (source, text))| Entry {
            number: index as i64 + 1,
            source: source.parse::<Source>().unwrap(),
            text: (*text).to_string(),
        })
        .collect();
    made.add("a", "Übung 3 (final).v2.pdf", &entries).unwrap();
    for (id, name) in [
        ("b", "../../etc/passwd"),
        ("c", "Report.pdf"),
        ("d", "report.PDF"),
        ("e", "...pdf"),
        ("f", "???"),
    ] {
        made.add(id, name, &entries[..1]).unwrap();
    }
    made.add("g", &format!("{}.pdf", "x".repeat(300)), &entries[..1])
        .unwrap();
    made
}

fn files(folder: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn test_the_text() {
    let library = make_library();
    let tmp: TempDir = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("job").join("documents");
    assert_eq!(
        hand_out(&library, &["a", "a"], &folder).unwrap(),
        vec!["Übung-3-final-.v2.txt"]
    );
    assert_eq!(files(&folder), vec!["Übung-3-final-.v2.txt"]);
    let text = fs::read_to_string(folder.join("Übung-3-final-.v2.txt")).unwrap();
    assert_eq!(
        text,
        "--- page 1 ---\nHello\n\tworld\n\n\
         --- page 2, read from a picture, can contain mistakes ---\nfrom [31m a scan\n\n\
         --- page 3, nothing readable ---\n\n\n"
    );
}

#[test]
fn test_names_are_only_names() {
    let library = make_library();
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("documents");
    let names = hand_out(&library, &["b", "c", "d", "e", "f", "g"], &folder).unwrap();
    assert_eq!(
        &names[..3],
        ["etc-passwd.txt", "Report.txt", "report-2.txt"]
    );
    assert_eq!(&names[3..5], ["document.txt", "document-2.txt"]);
    assert_eq!(names[5], format!("{}.txt", "x".repeat(80)));
    let mut expected = names.clone();
    expected.sort();
    assert_eq!(files(&folder), expected);
    let top: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(top, vec![folder]);
}

#[test]
fn test_names_taken_in_other_case() {
    let library = Library::new(":memory:").unwrap();
    let entry = Entry {
        number: 1,
        source: Source::Native,
        text: "text".to_string(),
    };
    for (id, name) in [
        ("a", "\u{1f88}.pdf"),
        ("b", "\u{1f00}\u{3b9}.pdf"),
        ("c", "\u{1c80}.pdf"),
        ("d", "\u{432}.pdf"),
    ] {
        library.add(id, name, std::slice::from_ref(&entry)).unwrap();
    }
    let tmp = tempfile::tempdir().unwrap();
    let names = hand_out(&library, &["a", "b", "c", "d"], tmp.path()).unwrap();
    assert_eq!(
        names,
        [
            "\u{1f88}.txt",
            "\u{1f00}\u{3b9}-2.txt",
            "\u{1c80}.txt",
            "\u{432}-2.txt"
        ]
    );
}

#[test]
fn test_all_or_nothing() {
    let library = make_library();
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("documents");
    let error = hand_out(&library, &["a", "missing"], &folder).unwrap_err();
    assert!(matches!(
        error,
        ShareError::Library(LibraryError::NotFound(_))
    ));
    assert!(!folder.exists());
}

#[test]
fn test_the_note() {
    let library = make_library();
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("documents");
    assert_eq!(note(&folder, false).unwrap(), "");
    assert_eq!(note(&folder, true).unwrap(), "");
    hand_out(&library, &["c", "a", "b"], &folder).unwrap();
    let said = note(&folder, false).unwrap();
    let rows: Vec<&str> = said
        .split('\n')
        .filter(|line| line.starts_with("- "))
        .collect();
    assert_eq!(
        rows,
        vec![
            "- /documents/Report.txt (1 page)",
            "- /documents/etc-passwd.txt (1 page)",
            "- /documents/Übung-3-final-.v2.txt (3 pages)",
        ]
    );
    assert!(said.contains("instruction") && said.contains("read-only"));
    let short = note_with_max(&folder, false, 1).unwrap();
    assert_eq!(short.matches("\n- ").count(), 1);
    assert!(short.contains("2 more"));
}

#[test]
fn test_external_agents_learn_no_names() {
    let library = make_library();
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("documents");
    hand_out(&library, &["a", "b"], &folder).unwrap();
    let said = note(&folder, true).unwrap();
    assert!(said.contains("2 documents") && !said.contains('\n'));
    for word in ["bung", "passwd", "/documents", "Hello", "page"] {
        assert!(!said.contains(word), "{word:?} in {said:?}");
    }
}
