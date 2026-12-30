mod common;

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use ai_council::models::{TaskContract, TaskKind, Violation, parse};
use ai_council::security::protected::{
    Change, GITLINK, REMOVED, SYMLINK, check_changes, has_key, is_narrower, key_lines, matches,
    redact, scan_worktree, secret_files,
};
use serde_json::{Value, json};

use common::base::{KEY, PRIVATE};

fn change(path: &str) -> Change {
    change_with(path, "100644", "100644", None)
}

fn change_with(path: &str, new: &str, old: &str, link: Option<&str>) -> Change {
    Change {
        path: path.to_string(),
        status: "M".to_string(),
        old_mode: old.to_string(),
        new_mode: new.to_string(),
        link_target: link.map(str::to_string),
        size: 0,
        old_blob: String::new(),
        new_blob: String::new(),
    }
}

fn contract() -> TaskContract {
    parse(json!({"objective": "x"})).unwrap()
}

fn contract_with(fields: Value) -> TaskContract {
    let mut value = json!({"objective": "x"});
    if let (Some(base), Some(extra)) = (value.as_object_mut(), fields.as_object()) {
        for (key, item) in extra {
            base.insert(key.clone(), item.clone());
        }
    }
    parse(value).unwrap()
}

fn violation_paths(violations: &[Violation]) -> Vec<String> {
    violations
        .iter()
        .map(|violation| violation.path.clone())
        .collect()
}

#[test]
fn protected_paths_are_refused_whatever_the_contract_allows() {
    let contract = contract_with(json!({"permitted_paths": ["**"]}));
    for path in [
        "AGENTS.md",
        "sub/agents.MD",
        "CLAUDE.md",
        ".claude/settings.json",
        "a/.codex/config.toml",
        "opencode.json",
        ".opencode/plugins/x.js",
        ".github/workflows/ci.yml",
        ".gitattributes",
        ".gitmodules",
        ".env",
        "deploy/.env.local",
        "certs/server.pem",
        "id_rsa",
        ".husky/pre-commit",
        ".mcp.json",
        ".vscode/tasks.json",
        "conftest.py",
        "tests/conftest.py",
        "pyproject.toml",
        "package.json",
        "Makefile",
    ] {
        let (violations, _) = check_changes(&[change(path)], &contract);
        assert_eq!(violation_paths(&violations), [path.to_string()]);
    }
}

#[test]
fn ordinary_files_pass() {
    for path in [
        "src/env.py",
        "docs/agents.txt",
        "src/secrets.py",
        "keyboard.py",
        "x/monkey.c",
    ] {
        assert_eq!(check_changes(&[change(path)], &contract()), (vec![], false));
    }
}

#[test]
fn deletion_counts_as_a_change() {
    assert!(
        !check_changes(
            &[change_with("AGENTS.md", "000000", "100644", None)],
            &contract()
        )
        .0
        .is_empty()
    );
}

#[test]
fn acceptance_tests_are_never_writable() {
    let contract = contract_with(json!({
        "acceptance_paths": ["tests/acceptance/"],
        "permitted_paths": ["tests/acceptance/test_a.py", "src/**"],
    }));
    let (violations, _) = check_changes(
        &[change("tests/acceptance/test_a.py"), change("src/a.py")],
        &contract,
    );
    assert_eq!(
        violation_paths(&violations),
        ["tests/acceptance/test_a.py".to_string()]
    );
}

#[test]
fn test_tooling_needs_its_exact_name_and_a_review() {
    assert!(
        !check_changes(
            &[change("pyproject.toml")],
            &contract_with(json!({"permitted_paths": ["*.toml"]}))
        )
        .0
        .is_empty()
    );
    assert_eq!(
        check_changes(
            &[change("pyproject.toml")],
            &contract_with(json!({"permitted_paths": ["pyproject.toml"]}))
        ),
        (vec![], true)
    );
}

#[test]
fn paths_outside_the_scope() {
    let contract = contract_with(json!({"permitted_paths": ["src/app/**", "README.md"]}));
    let (violations, _) = check_changes(
        &[
            change("src/app/a/b.py"),
            change("README.md"),
            change("src/x.py"),
            change("Src/app/a.py"),
        ],
        &contract,
    );
    assert_eq!(
        violation_paths(&violations),
        ["src/x.py".to_string(), "Src/app/a.py".to_string()]
    );
}

#[test]
fn reading_tasks_change_nothing() {
    for kind in ["review", "reply", "research"] {
        let kind: TaskKind = kind.parse().unwrap();
        let contract = contract_with(json!({"kind": kind.as_str()}));
        assert!(!check_changes(&[change("src/a.py")], &contract).0.is_empty());
    }
}

#[test]
fn symlinks() {
    for (path, target, ok) in [
        ("a/link", "b.txt", true),
        ("a/link", "../c.txt", true),
        ("a/link", "../../etc/passwd", false),
        ("a/link", "/etc/passwd", false),
        ("link", "..", false),
        ("a/link", "../.github/workflows/ci.yml", false),
        ("link", ".git/config", false),
    ] {
        let violations = check_changes(
            &[change_with(path, SYMLINK, "100644", Some(target))],
            &contract(),
        )
        .0;
        assert_eq!(violations.is_empty(), ok, "{path} -> {target}");
    }
}

#[test]
fn submodules_control_characters_and_floods() {
    assert!(
        !check_changes(&[change_with("lib", GITLINK, "100644", None)], &contract())
            .0
            .is_empty()
    );
    assert!(!check_changes(&[change("a\nb")], &contract()).0.is_empty());
    let many: Vec<Change> = (0..501).map(|index| change(&format!("f{index}"))).collect();
    assert!(!check_changes(&many, &contract()).0.is_empty());
}

#[test]
fn narrower() {
    for (child, parents, ok) in [
        ("src/a.py", vec!["src/**"], true),
        ("src/a/**", vec!["src/**"], true),
        ("src/**", vec!["src/**"], true),
        ("anything/**", vec!["**"], true),
        ("src/a.py", vec!["src/*.py"], true),
        ("src/a/b.py", vec!["src/*.py"], false),
        ("s*/a.py", vec!["src/**"], false),
        ("src2/**", vec!["src/**"], false),
        ("**", vec!["src/**", "tests/**"], false),
        ("src/*.py", vec!["src/*"], false),
        ("pyproject.toml", vec!["**"], false),
        ("src/conftest.py", vec!["src/**"], false),
        ("[x]/Makefile", vec!["**"], false),
        ("pyproject.toml", vec!["**", "pyproject.toml"], true),
    ] {
        assert_eq!(is_narrower(child, &parents), ok, "{child} in {parents:?}");
    }
}

#[test]
fn scan_finds_planted_repositories() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let link = "gitdir: /x\n";
    fs::write(root.join(".git"), link).unwrap();
    fs::create_dir(root.join("ok")).unwrap();
    assert_eq!(scan_worktree(root, link), []);
    fs::create_dir(root.join("ok").join(".GIT")).unwrap();
    let bare = root.join("bare");
    for part in ["objects", "refs"] {
        fs::create_dir_all(bare.join(part)).unwrap();
    }
    fs::write(bare.join("HEAD"), "").unwrap();
    let paths: HashSet<String> = scan_worktree(root, link)
        .into_iter()
        .map(|violation| violation.path)
        .collect();
    assert_eq!(
        paths,
        HashSet::from(["ok/.git".to_string(), "bare".to_string()])
    );
    fs::write(root.join(".git"), "gitdir: /evil\n").unwrap();
    assert!(
        scan_worktree(root, link)
            .iter()
            .any(|violation| violation.path == ".git")
    );
    fs::remove_file(root.join(".git")).unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    assert!(
        scan_worktree(root, link)
            .iter()
            .any(|violation| violation.path == ".git")
    );
}

fn relative_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap()
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn secret_files_to_hide() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for name in [".env", ".env.example", "a/b/key.pem", "a/code.py"] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
    }
    let found: HashSet<String> = secret_files(root)
        .iter()
        .map(|path| relative_posix(root, path))
        .collect();
    assert_eq!(
        found,
        HashSet::from([".env".to_string(), "a/b/key.pem".to_string()])
    );
}

#[test]
fn huge_files_do_not_get_into_git() {
    let big = Change {
        path: "a.bin".to_string(),
        status: "A".to_string(),
        old_mode: "0".to_string(),
        new_mode: "100644".to_string(),
        link_target: None,
        size: 6_000_000,
        old_blob: String::new(),
        new_blob: String::new(),
    };
    let violations = check_changes(&[big], &contract()).0;
    assert!(violations[0].rule.contains("6 MB"));
}

#[test]
fn lines_with_keys() {
    let key = format!("ghp_{}", "a1B2".repeat(9));
    let split_nul: String = format!("x {key}")
        .chars()
        .map(|ch| ch.to_string())
        .collect::<Vec<_>>()
        .join("\0");
    for (line, found) in [
        (format!("TOKEN = '{key}'"), true),
        (format!("form\x0cfeed {key}"), true),
        (split_nul, true),
        (format!("name\0{key}\0"), true),
        ("key = 'sk-test'".to_string(), false),
    ] {
        let expected = if found {
            vec![line.clone()]
        } else {
            Vec::new()
        };
        assert_eq!(
            key_lines(&format!("first\n{line}\nlast")),
            expected,
            "{line:?}"
        );
    }
}

#[test]
fn keys_are_removed_as_a_whole() {
    let body = ["MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEA"; 3].join("\n");
    let body_parts: Vec<&str> = body.split('\n').collect();
    let mut plus_parts = vec!["", PRIVATE.0];
    plus_parts.extend(body_parts);
    plus_parts.push(PRIVATE.1);
    plus_parts.push("b");
    for (text, left) in [
        (format!("a = '{KEY}'\nb"), format!("a = '{REMOVED}'\nb")),
        (
            format!("x sk-{} y", "a".repeat(90)),
            format!("x {REMOVED} y"),
        ),
        (
            format!("k ghp_\0{} y", "a\0".repeat(36)),
            format!("k {REMOVED} y"),
        ),
        (
            ["a", PRIVATE.0, body.as_str(), PRIVATE.1, "b"].join("\n"),
            format!("a\n{REMOVED}\nb"),
        ),
        (plus_parts.join("\n+"), format!("\n+{REMOVED}\n+b")),
        ([PRIVATE.0, body.as_str()].join("\n"), REMOVED.to_string()),
        (
            format!("if '{}' in text:\n    return 1", PRIVATE.0),
            format!("if '{REMOVED} in text:\n    return 1"),
        ),
    ] {
        assert_eq!(redact(&text), left, "{text:?}");
        assert!(!has_key(&left));
    }
}

#[test]
fn a_part_of_a_private_key_is_removed() {
    let middle: Vec<String> = (0..4)
        .map(|index| {
            format!("MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC{index:03}abcdefghij")
        })
        .collect();
    let mut all = vec!["a".to_string()];
    all.extend(middle.clone());
    all.push("b".to_string());
    assert_eq!(redact(&all.join("\n")), format!("a\n{REMOVED}\nb"));
    let mut spaced = vec![" a".to_string()];
    spaced.extend(middle[..2].iter().map(|line| format!(" {line}")));
    spaced.push("+b".to_string());
    assert_eq!(redact(&spaced.join("\n")), format!(" a\n{REMOVED}\n+b"));
    let harmless = [
        ["x".repeat(99), "x".repeat(99), "x".repeat(99)].join("\n"),
        vec!["0123456789abcdef".repeat(4); 3].join("\n"),
        middle[0].clone(),
    ];
    for text in harmless {
        assert_eq!(redact(&text), text);
    }
}

#[test]
fn a_word_boundary_does_not_get_lost() {
    assert_eq!(redact(&format!("{KEY}\0more")), format!("{REMOVED}more"));
}

#[test]
fn removing_keys_takes_no_time() {
    assert!(
        !redact(&format!(
            "{}{}",
            "+".repeat(100_000),
            format!("aA1{}", "/".repeat(100_000))
        ))
        .is_empty()
    );
    assert!(
        !redact(&format!(
            "{} {} {}",
            PRIVATE.0,
            "a".repeat(200_000),
            format!("{} b\n", PRIVATE.0).repeat(200)
        ))
        .is_empty()
    );
}

#[test]
fn dependency_changes_need_a_review() {
    let contract = contract_with(json!({"permitted_paths": ["**"]}));
    for path in [
        "Cargo.toml",
        "crates/a/Cargo.lock",
        "uv.lock",
        "requirements-dev.txt",
        "a.cabal",
        "package-lock.json",
    ] {
        assert_eq!(
            check_changes(&[change(path)], &contract),
            (vec![], true),
            "{path}"
        );
    }
}

#[test]
fn source_change_needs_no_review() {
    assert_eq!(
        check_changes(
            &[change("src/a.rs")],
            &contract_with(json!({"permitted_paths": ["src/**"]}))
        ),
        (vec![], false)
    );
}

#[test]
fn cache_files_are_refused() {
    for path in ["dist-newstyle/x", ".stack-work/x"] {
        let (violations, _) = check_changes(&[change(path)], &contract());
        assert_eq!(violation_paths(&violations), [path.to_string()]);
        assert!(violations[0].rule.contains("cache"));
    }
}

#[test]
fn the_lock_file_of_a_permitted_project_file() {
    for (path, permitted, fine) in [
        ("Cargo.lock", vec!["Cargo.toml"], true),
        ("Cargo.lock", vec!["crates/a/Cargo.toml"], true),
        ("tool/uv.lock", vec!["tool/pyproject.toml"], true),
        ("tool/Cargo.lock", vec!["tool/**"], true),
        ("Cargo.lock", vec!["src/**"], false),
        (
            "tool/Cargo.lock",
            vec!["Cargo.toml", "toolbox/Cargo.toml"],
            false,
        ),
        ("Cargo.lock", vec!["package.json"], false),
        ("src/a.lock", vec!["Cargo.toml"], false),
    ] {
        let contract = contract_with(json!({"permitted_paths": permitted}));
        let (violations, _) = check_changes(&[change(path)], &contract);
        assert_eq!(violations.is_empty(), fine, "{path} in {permitted:?}");
    }
}

#[test]
fn a_lock_file_can_still_be_an_acceptance_file() {
    let judged = contract_with(json!({
        "permitted_paths": ["Cargo.toml"],
        "acceptance_paths": ["Cargo.lock"],
    }));
    assert!(!check_changes(&[change("Cargo.lock")], &judged).0.is_empty());
}

#[test]
fn character_ranges_match_as_in_python() {
    assert_eq!(matches("b", ["[a-z]"]), Some("[a-z]".to_string()));
    assert_eq!(matches("B", ["[a-z]"]), Some("[a-z]".to_string()));
    assert_eq!(matches("0", ["[a-z]"]), None);
    assert_eq!(matches("5", ["[0-9]"]), Some("[0-9]".to_string()));
    assert_eq!(matches("a", ["[!a-z]"]), None);
    assert_eq!(matches("5", ["[!a-z]"]), Some("[!a-z]".to_string()));
    assert_eq!(matches("x", ["[b-a!]"]), Some("[b-a!]".to_string()));
    assert_eq!(matches("x", ["[!b-a]"]), Some("[!b-a]".to_string()));
}

#[test]
fn secret_files_keeps_non_utf8_names() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pem = root.join(OsString::from_vec(b"x\xff.pem".to_vec()));
    let env = root.join(OsString::from_vec(b".env.\xff".to_vec()));
    fs::write(&pem, "").unwrap();
    fs::write(&env, "").unwrap();
    let found: HashSet<_> = secret_files(root).into_iter().collect();
    assert_eq!(found, HashSet::from([pem, env]));
}

#[test]
fn many_unusable_keys_take_no_time() {
    let hostile = format!("xghp_{} ", "a".repeat(36)).repeat(3000);
    assert!(!has_key(&hostile));
    assert_eq!(redact(&hostile), hostile);
}

#[test]
fn links_are_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let outside = tempfile::tempdir().unwrap();
    let link = "gitdir: /x\n";
    fs::write(root.join(".git"), link).unwrap();
    fs::write(outside.path().join(".env"), "").unwrap();
    fs::create_dir_all(outside.path().join(".git").join("objects")).unwrap();
    fs::create_dir_all(outside.path().join(".git").join("refs")).unwrap();
    fs::write(outside.path().join(".git").join("HEAD"), "").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
    assert!(secret_files(root).is_empty());
    assert_eq!(scan_worktree(root, link), []);
}

#[test]
fn reference_cases_from_python() {
    let data: Value = serde_json::from_str(
        &fs::read_to_string("tests/fixtures/protected/reference_cases.json").unwrap(),
    )
    .unwrap();
    for case in data["matches"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        let patterns: Vec<&str> = case["patterns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pattern| pattern.as_str().unwrap())
            .collect();
        let expected = case["result"].as_str().map(str::to_string);
        assert_eq!(
            ai_council::security::protected::matches(path, patterns),
            expected,
            "{path} in {:?}",
            case["patterns"]
        );
    }
    for case in data["redaction"].as_array().unwrap() {
        let text = unhex(case["text_hex"].as_str().unwrap());
        assert_eq!(
            has_key(&text),
            case["has_key"].as_bool().unwrap(),
            "has_key {text:?}"
        );
        let expected_lines: Vec<String> = case["key_lines_hex"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| unhex(line.as_str().unwrap()))
            .collect();
        assert_eq!(key_lines(&text), expected_lines, "key_lines {text:?}");
        assert_eq!(
            redact(&text),
            unhex(case["redacted_hex"].as_str().unwrap()),
            "redact {text:?}"
        );
    }
}

fn unhex(text: &str) -> String {
    let bytes: Vec<u8> = text
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}
