//! How a change that a senior agent wrote gets into the workspace of a junior.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use nix::sys::stat::Mode;

use ai_council::security::writing::{ApplyError, apply, apply_with_max_file};

fn tree() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let root = base.join("tree");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(root.join("src/a.py"), "one\ntwo\nthree\n").unwrap();
    fs::write(root.join("run.sh"), "echo\n").unwrap();
    fs::set_permissions(root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir(base.join("outside")).unwrap();
    fs::write(base.join("outside/private"), "private").unwrap();
    (tmp, root)
}

fn collect(root: &Path, folder: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            collect(root, &path, found);
        } else if kind.is_file() {
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            found.insert(name, fs::read(&path).unwrap());
        }
    }
}

fn content(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    collect(root, root, &mut found);
    found
}

#[test]
fn test_files_and_edits() {
    let (_tmp, tree) = tree();
    let edits = vec![
        ("src/a.py", "two", "2"),
        ("src/a.py", "2\nthree", "2\n3"),
        ("run.sh", "echo", "ls"),
    ];
    apply(
        &tree,
        vec![
            ("new/deep/b.py", Some("b\r\n")),
            ("src/c.py", Some("")),
        ],
        edits,
    )
    .unwrap();
    let expected: BTreeMap<String, Vec<u8>> = BTreeMap::from([
        ("src/a.py".to_string(), b"one\n2\n3\n".to_vec()),
        ("run.sh".to_string(), b"ls\n".to_vec()),
        ("new/deep/b.py".to_string(), b"b\r\n".to_vec()),
        ("src/c.py".to_string(), b"".to_vec()),
    ]);
    assert_eq!(content(&tree), expected);
    assert_eq!(
        fs::metadata(tree.join("run.sh")).unwrap().permissions().mode() & 0o777,
        0o755
    );
    apply(
        &tree,
        vec![
            ("src/a.py", None::<&str>),
            ("src/c.py", Some("c")),
        ],
        Vec::<(&str, &str, &str)>::new(),
    )
    .unwrap();
    let left: Vec<String> = content(&tree).into_keys().collect();
    assert_eq!(left, vec!["new/deep/b.py", "run.sh", "src/c.py"]);
}

#[test]
fn test_all_or_nothing() {
    let (_tmp, tree) = tree();
    let cases: Vec<(Vec<(&str, Option<&str>)>, Vec<(&str, &str, &str)>, &str)> = vec![
        (vec![], vec![("src/a.py", "four", "4")], "not in the file"),
        (vec![], vec![("src/a.py", "t", "T")], "2 times"),
        (
            vec![],
            vec![("src/b.py", "a", "b")],
            "no such text file",
        ),
        (vec![("gone.py", None)], vec![], "no such file"),
        (vec![("gone/a.py", None)], vec![], "no such file"),
        (vec![("lib", Some("x"))], vec![], "not an ordinary file"),
        (
            vec![("src/a.py/b", Some("x"))],
            vec![],
            "src/a.py is not a folder",
        ),
        (
            vec![("../outside/private", Some("x"))],
            vec![],
            "not a path",
        ),
        (vec![("/etc/x", Some("x"))], vec![], "not a path"),
        (
            vec![("src/.GIT/config", Some("x"))],
            vec![],
            "not a path",
        ),
        (vec![("", Some("x"))], vec![], "not a path"),
        (
            vec![("new", Some("x")), ("new/a.py", Some("x"))],
            vec![],
            "a file and a folder",
        ),
    ];
    for (files, edits, why) in cases {
        let before = content(&tree);
        let mut combined: Vec<(&str, Option<&str>)> = vec![
            ("src/first.py", Some("x")),
            ("run.sh", Some("y")),
        ];
        for (key, value) in files {
            if let Some(slot) = combined.iter_mut().find(|(name, _)| *name == key) {
                slot.1 = value;
            } else {
                combined.push((key, value));
            }
        }
        let error = apply(&tree, combined, edits).unwrap_err();
        assert!(matches!(error, ApplyError::NotApplied(_)), "{why}: {error}");
        assert!(error.to_string().contains(why), "{why}: {error}");
        assert_eq!(content(&tree), before, "{why}");
    }
}

#[test]
fn test_links_are_never_followed() {
    let (tmp, tree) = tree();
    let outside = tmp.path().join("outside");
    symlink(&outside, tree.join("link")).unwrap();
    symlink(outside.join("private"), tree.join("file")).unwrap();
    for path in ["link/private", "link/new", "file"] {
        let attempts: Vec<(Vec<(&str, Option<&str>)>, Vec<(&str, &str, &str)>)> = vec![
            (vec![(path, Some("x"))], vec![]),
            (vec![], vec![(path, "private", "public")]),
        ];
        for (files, edits) in attempts {
            let error = apply(&tree, files, edits).unwrap_err();
            assert!(matches!(error, ApplyError::NotApplied(_)), "{path}: {error}");
        }
    }
    let expected: BTreeMap<String, Vec<u8>> =
        BTreeMap::from([("private".to_string(), b"private".to_vec())]);
    assert_eq!(content(&outside), expected);
}

#[test]
fn test_a_link_can_be_deleted() {
    let (tmp, tree) = tree();
    let outside = tmp.path().join("outside");
    symlink(outside.join("private"), tree.join("file")).unwrap();
    apply(
        &tree,
        vec![("file", None::<&str>)],
        Vec::<(&str, &str, &str)>::new(),
    )
    .unwrap();
    assert!(fs::symlink_metadata(tree.join("file")).is_err());
    assert!(outside.join("private").exists());
}

#[test]
fn test_what_is_no_text_or_too_big() {
    let (_tmp, tree) = tree();
    fs::write(tree.join("image"), b"\xff\xfe\x00").unwrap();
    nix::unistd::mkfifo(&tree.join("pipe"), Mode::from_bits_truncate(0o600)).unwrap();
    for path in ["image", "pipe"] {
        let error = apply(
            &tree,
            Vec::<(&str, Option<&str>)>::new(),
            vec![(path, "a", "b")],
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("no such text file"),
            "{path}: {error}"
        );
    }
    let error = apply_with_max_file(
        &tree,
        vec![("big", Some("four"))],
        Vec::<(&str, &str, &str)>::new(),
        3,
    )
    .unwrap_err();
    assert!(error.to_string().contains("too big"), "{error}");
}
