mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use ai_council::security::reading::{MAX_AT_ONCE, MAX_FILE, Reader};
use tempfile::TempDir;

use common::base::{KEY, PRIVATE};

fn tree() -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    fs::write(base.join("secret.txt"), "outside").unwrap();
    let root = base.join("tree");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join(".git"), "gitdir: /x").unwrap();
    fs::write(root.join("src/a.py"), "x = 1\n").unwrap();
    fs::write(root.join("src/fence.md"), "````\ncode\n````\n").unwrap();
    fs::write(root.join("src/data.bin"), b"a\0b").unwrap();
    fs::write(root.join(".env"), "PASSWORD=x").unwrap();
    fs::write(root.join("key.txt"), format!("{}\n", PRIVATE.0)).unwrap();
    symlink(base.join("secret.txt"), root.join("link.txt")).unwrap();
    symlink(base, root.join("out")).unwrap();
    nix::unistd::mkfifo(
        &root.join("pipe"),
        nix::sys::stat::Mode::from_bits_truncate(0o600),
    )
    .unwrap();
    (tmp, root)
}

#[test]
fn test_listing() {
    let (_tmp, root) = tree();
    let _socket = std::os::unix::net::UnixListener::bind(root.join("server.sock")).unwrap();
    let text = Reader::new(&root, 1000, None).listing(None);
    assert!(text.contains("server.sock"));
    assert!(text.contains("src/a.py"));
    assert!(text.lines().any(|line| line == "link.txt"));
    assert!(!text.lines().any(|line| line == "out"));
    assert!(!text.contains(".git\n"));
    assert!(!text.contains("out/secret.txt"));
    assert!(!text.contains(".env"));
    fs::write(root.join(format!("{KEY}.txt")), "").unwrap();
    assert!(!Reader::new(&root, 1000, "").listing(None).contains(KEY));
}

#[test]
fn test_quotes_each_file_once() {
    let (_tmp, root) = tree();
    let mut reader = Reader::new(&root, 1000, "");
    assert_eq!(
        reader.quote(["src/a.py", "src/a.py"]),
        "File src/a.py:\n```\nx = 1\n\n```"
    );
    assert_eq!(reader.quote(["src/a.py"]), "");
}

#[test]
fn test_a_file_cannot_end_its_own_quote() {
    let (_tmp, root) = tree();
    assert!(
        Reader::new(&root, 1000, "")
            .quote(["src/fence.md"])
            .ends_with("\n`````")
    );
}

#[test]
fn test_what_is_never_shown() {
    let (_tmp, root) = tree();
    let names = vec![
        "link.txt".to_string(),
        "out/secret.txt".to_string(),
        "../secret.txt".to_string(),
        "src/../../secret.txt".to_string(),
        "/etc/passwd".to_string(),
        ".git".to_string(),
        "src".to_string(),
        "no".to_string(),
        "".to_string(),
        "a\0b".to_string(),
        "x".repeat(5000),
        ".env".to_string(),
        "key.txt".to_string(),
        "src/data.bin".to_string(),
        ".env/".to_string(),
        "./.env".to_string(),
        "src/../.env".to_string(),
        "src//../.env".to_string(),
        ".ENV".to_string(),
        ".GIT/config".to_string(),
        "src/a.py/x".to_string(),
        "pipe".to_string(),
        ".".to_string(),
        "/".to_string(),
    ];
    for name in names {
        let text = Reader::new(&root, 1000, "").quote([name.as_str()]);
        assert!(text.starts_with("File ") && text.ends_with(']'), "{name:?}: {text}");
        for word in ["outside", "root:", "gitdir", "PASSWORD", "BEGIN"] {
            assert!(!text.contains(word), "{name:?}: {text}");
        }
    }
}

#[test]
fn test_the_budget_holds_for_all_files_together() {
    let (_tmp, root) = tree();
    fs::write(root.join("big"), "b".repeat(MAX_FILE + 5)).unwrap();
    let mut reader = Reader::new(&root, MAX_FILE + 3, "");
    assert!(
        reader
            .quote(["big"])
            .contains(&format!("[cut after {MAX_FILE} characters]"))
    );
    let second = reader.quote(["src/a.py"]);
    assert!(second.contains("x =") && !second.contains("x = 1"));
    assert!(reader.quote(["src/fence.md"]).contains("no room"));
}

#[test]
fn test_files_beyond_the_limit_are_not_forgotten() {
    let (_tmp, root) = tree();
    let names: Vec<String> = (0..MAX_AT_ONCE + 2).map(|n| format!("f{n}")).collect();
    for name in &names {
        fs::write(root.join(name), format!("content of {name}.")).unwrap();
    }
    let mut reader = Reader::new(&root, 100_000, "");
    let first = reader.quote(&names);
    assert!(first.contains("content of f39."));
    assert!(!first.contains("f40"));
    assert!(first.ends_with("[2 more were asked for; only 40 at a time]"));
    let second = reader.quote(&names);
    assert!(second.contains("content of f40."));
    assert!(second.contains("content of f41."));
    assert!(!second.contains("more were asked"));
}

#[test]
fn test_one_name_for_each_file() {
    let (_tmp, root) = tree();
    let mut reader = Reader::new(&root, 1000, "");
    assert_eq!(
        reader.quote(["./src//a.py", "src/a.py", "src/a.py/"]),
        "File src/a.py:\n```\nx = 1\n\n```"
    );
}

#[test]
fn test_a_link_that_appears_while_reading_leads_nowhere() {
    for before in [true, false] {
        for part in ["src", "a.py"] {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path();
            fs::write(base.join("secret.txt"), "outside").unwrap();
            fs::write(base.join("a.py"), "outside").unwrap();
            let root = base.join("tree");
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(root.join("src/a.py"), "x = 1\n").unwrap();

            let target = if part == "src" {
                root.join("src")
            } else {
                root.join("src/a.py")
            };
            let link_to = if part == "src" {
                base.to_path_buf()
            } else {
                base.join("a.py")
            };
            let mut swapped = false;
            let mut hook = |opened: &str, after: bool| {
                if opened == part && after != before && !swapped {
                    swapped = true;
                    fs::rename(&target, base.join("moved")).unwrap();
                    symlink(&link_to, &target).unwrap();
                }
            };
            let mut reader = Reader::new(&root, 1000, "");
            let text = reader.quote_with_hook(["src/a.py"], &mut hook);
            if before {
                assert!(text.contains("there is no such file"), "{text}");
            } else {
                assert!(text.contains("x = 1"), "{text}");
            }
            assert!(!text.contains("outside"), "{text}");
        }
    }
}

#[test]
fn test_budget_counts_characters_not_bytes() {
    let (_tmp, root) = tree();
    fs::write(root.join("text"), "é🙂x").unwrap();
    let mut reader = Reader::new(&root, 2, "");
    let text = reader.quote(["text"]);
    assert_eq!(
        text,
        "File text:\n```\né🙂\n[cut after 2 characters]\n```"
    );
    assert_eq!(reader.left, 0);
}
