mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use ai_council::skills::{SkillReader, catalog, discover, is_skill_path};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn py_files(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = fs::metadata(&path).map(|meta| meta.is_dir()).unwrap_or(false);
        if is_dir {
            py_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "py") {
            found.push(path);
        }
    }
}

#[test]
fn test_the_three_required_skills_are_bundled_and_parsed() {
    let found: std::collections::HashMap<String, ai_council::skills::Skill> =
        discover(&root().join("skills"))
            .into_iter()
            .map(|skill| (skill.id.clone(), skill))
            .collect();
    for (skill_id, snippet) in [
        ("ponytail", "Lazy senior dev mode"),
        ("scientific-writing", "scientific manuscripts"),
        ("stop-slop", "Remove AI writing patterns"),
    ] {
        assert!(found.contains_key(skill_id));
        let skill = &found[skill_id];
        assert_eq!(skill.name, skill_id);
        assert!(skill.description.contains(snippet));
        assert!(!skill.description.contains('\n'));
    }
}

#[test]
fn test_discover_ignores_missing_hidden_and_symlinked_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    assert!(discover(&base.join("missing")).is_empty());
    let skills = base.join("skills");
    fs::create_dir(&skills).unwrap();
    let outside = base.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(
        outside.join("SKILL.md"),
        "---\nname: outside\ndescription: nope\n---\nbody\n",
    )
    .unwrap();
    symlink(&outside, skills.join("linked-dir")).unwrap();
    fs::create_dir(skills.join(".hidden")).unwrap();
    fs::write(
        skills.join(".hidden/SKILL.md"),
        "---\nname: hidden\n---\n",
    )
    .unwrap();
    fs::create_dir(skills.join("linked-file")).unwrap();
    symlink(
        outside.join("SKILL.md"),
        skills.join("linked-file/SKILL.md"),
    )
    .unwrap();
    fs::create_dir(skills.join("no-skill-md")).unwrap();
    fs::create_dir(skills.join("plain")).unwrap();
    fs::write(
        skills.join("plain/SKILL.md"),
        "---\ndescription: |\n  line one\n  line two\n---\n# Plain\n",
    )
    .unwrap();
    fs::create_dir(skills.join("quoted")).unwrap();
    fs::write(
        skills.join("quoted/SKILL.md"),
        "---\nname: \"Quoted Skill\"\ndescription: 'Short text.'\n---\n",
    )
    .unwrap();

    let found: Vec<(String, String, String)> = discover(&skills)
        .into_iter()
        .map(|skill| (skill.id, skill.name, skill.description))
        .collect();
    assert_eq!(
        found,
        vec![
            (
                "plain".to_string(),
                "plain".to_string(),
                "line one line two".to_string()
            ),
            (
                "quoted".to_string(),
                "Quoted Skill".to_string(),
                "Short text.".to_string()
            ),
        ]
    );
}

#[test]
fn test_catalog_formats_entries_and_is_empty_without_skills() {
    assert_eq!(catalog(&[]), "");
    let text = catalog(&discover(&root().join("skills")));
    assert!(text.contains("need_files"));
    for name in ["ponytail", "scientific-writing", "stop-slop"] {
        assert!(text.contains(&format!("`/skills/{name}/SKILL.md`")));
    }
}

#[test]
fn test_skill_reader_quotes_skills_lists_supporting_files_and_blocks_escape() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let secret = base.join("secret.txt");
    fs::write(&secret, "top secret\n").unwrap();
    let skills_root = base.join("skills");
    let demo = skills_root.join("demo");
    fs::create_dir_all(demo.join("references")).unwrap();
    fs::write(
        demo.join("SKILL.md"),
        "---\nname: demo\ndescription: Demo.\n---\nUse references/guide.md.\n",
    )
    .unwrap();
    fs::write(demo.join("LICENSE"), "MIT\n").unwrap();
    fs::write(demo.join("references/guide.md"), "Guide body.\n").unwrap();
    symlink(&secret, demo.join("references/escape.md")).unwrap();

    let skills = discover(&skills_root);
    let mut reader = SkillReader::new(&skills_root, &skills, 10_000);
    assert!(is_skill_path("/skills/demo/SKILL.md") && is_skill_path("/skills"));
    assert!(!is_skill_path("skills/demo/SKILL.md"));

    let first = reader.quote(
        [
            "/skills/demo",
            "/skills/../secret.txt",
            "/skills/demo/references/escape.md",
        ],
        None,
    );
    assert!(first.contains("File /skills/demo/SKILL.md:"));
    assert!(first.contains("Use references/guide.md."));
    assert!(first.contains("- /skills/demo/references/guide.md"));
    assert!(!first.contains("LICENSE"));
    assert!(!first.contains("top secret"));
    assert!(first.contains("there is no such file"));

    let second = reader.quote(
        [
            "/skills/demo/references/guide.md",
            "/skills/demo/SKILL.md",
        ],
        None,
    );
    assert!(second.contains("File /skills/demo/references/guide.md:"));
    assert!(second.contains("Guide body."));
    assert!(!second.contains("Supporting files for demo:"));
}

#[test]
fn test_skill_reader_respects_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let skills_root = tmp.path().join("skills");
    fs::create_dir_all(skills_root.join("big")).unwrap();
    fs::write(
        skills_root.join("big/SKILL.md"),
        format!(
            "---\nname: big\ndescription: Big.\n---\n{}",
            "x".repeat(200)
        ),
    )
    .unwrap();
    let mut reader = SkillReader::new(&skills_root, &discover(&skills_root), 1000);
    let out = reader.quote(["/skills/big/SKILL.md"], Some(50));
    assert!(out.contains("[cut after 50 characters]"));
    assert_eq!(reader.left(), 0);
}

// deferred: tests/unit/test_skills.py::test_opencode_config_restricts_skills_and_external_directory: needs adapters::opencode

#[derive(Debug, PartialEq)]
enum Token {
    Ident(String),
    Sym(char),
    Newline,
}

fn lex_python(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '\r' || ch == '\n' {
            if ch == '\r' && i + 1 < chars.len() && chars[i + 1] == '\n' {
                i += 1;
            }
            tokens.push(Token::Newline);
            i += 1;
            continue;
        }
        if ch == '\\' {
            if i + 1 < chars.len() && chars[i + 1] == '\n' {
                i += 2;
                continue;
            }
            if i + 1 < chars.len() && chars[i + 1] == '\r' {
                i += 2;
                if i < chars.len() && chars[i] == '\n' {
                    i += 1;
                }
                continue;
            }
            tokens.push(Token::Sym('\\'));
            i += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            let quote = ch;
            let triple = i + 2 < chars.len() && chars[i + 1] == quote && chars[i + 2] == quote;
            if triple {
                i += 3;
                while i < chars.len() {
                    if chars[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if chars[i] == quote
                        && i + 2 < chars.len()
                        && chars[i + 1] == quote
                        && chars[i + 2] == quote
                    {
                        i += 3;
                        break;
                    }
                    i += 1;
                }
            } else {
                i += 1;
                while i < chars.len() {
                    let c = chars[i];
                    if c == '\\' {
                        i += 2;
                        continue;
                    }
                    if c == quote {
                        i += 1;
                        break;
                    }
                    if c == '\n' || c == '\r' {
                        break;
                    }
                    i += 1;
                }
            }
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(Token::Ident(chars[start..i].iter().collect()));
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        tokens.push(Token::Sym(ch));
        i += 1;
    }
    tokens
}

fn forbidden_imports(script: &Path, network: &[&str]) -> Vec<String> {
    let source = fs::read_to_string(script).unwrap();
    let tokens = lex_python(&source);
    let mut found = Vec::new();
    let mut check = |name: &str| {
        let top = name.split('.').next().unwrap_or(name);
        if network.contains(&top) {
            found.push(format!("{} imports {top}", script.display()));
        }
    };
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            Token::Ident(word) if word == "import" => {
                index += 1;
                let mut expect_module = true;
                while index < tokens.len() {
                    match &tokens[index] {
                        Token::Newline | Token::Sym(';') => break,
                        Token::Sym(',') => expect_module = true,
                        Token::Sym('.') => expect_module = false,
                        Token::Ident(name) => {
                            if expect_module {
                                check(name);
                                expect_module = false;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
            }
            Token::Ident(word) if word == "from" => {
                let mut look = index + 1;
                let mut module: Option<&str> = None;
                let mut is_import = false;
                while look < tokens.len() {
                    match &tokens[look] {
                        Token::Newline | Token::Sym(';') => break,
                        Token::Ident(name) if name == "import" => {
                            is_import = true;
                            break;
                        }
                        Token::Ident(name) => {
                            if module.is_none() {
                                module = Some(name.as_str());
                            }
                        }
                        _ => {}
                    }
                    look += 1;
                }
                if is_import {
                    if let Some(name) = module {
                        check(name);
                    }
                }
                index += 1;
            }
            _ => index += 1,
        }
    }
    found
}

#[test]
fn test_bundled_skill_scripts_make_no_network_or_subprocess_calls() {
    let network = [
        "aiohttp",
        "ftplib",
        "http",
        "httpx",
        "requests",
        "smtplib",
        "socket",
        "ssl",
        "subprocess",
        "urllib",
        "websockets",
    ];
    let mut scripts = Vec::new();
    py_files(&root().join("skills"), &mut scripts);
    scripts.sort();
    for script in scripts {
        let found = forbidden_imports(&script, &network);
        assert!(found.is_empty(), "{}", found.join("; "));
    }
    let tmp = tempfile::tempdir().unwrap();
    let inline = tmp.path().join("inline.py");
    fs::write(&inline, "if enabled: import requests\n").unwrap();
    assert!(!forbidden_imports(&inline, &network).is_empty());
}
