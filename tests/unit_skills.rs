mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use ai_council::skills::{INSIDE, SkillReader, catalog, discover, is_skill_path, opencode_config};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn py_files(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            py_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "py") {
            found.push(path);
        }
    }
}

#[test]
fn test_the_three_required_skills_are_bundled_and_parsed() {
    let found: std::collections::HashMap<String, ai_council::skills::Skill> =
        discover(&root().join("skills")).unwrap()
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
    assert!(discover(&base.join("missing")).unwrap().is_empty());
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

    let found: Vec<(String, String, String)> = discover(&skills).unwrap()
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
fn test_discover_reports_an_unreadable_skill_file() {
    use std::os::unix::fs::PermissionsExt;

    if nix::unistd::geteuid().is_root() {
        println!("skipped: running as root");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let skills = tmp.path().join("skills");
    fs::create_dir_all(skills.join("hidden")).unwrap();
    let file = skills.join("hidden/SKILL.md");
    fs::write(&file, "---\nname: hidden\n---\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    let error = discover(&skills).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn test_catalog_formats_entries_and_is_empty_without_skills() {
    assert_eq!(catalog(&[]), "");
    let text = catalog(&discover(&root().join("skills")).unwrap());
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

    let skills = discover(&skills_root).unwrap();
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
    let mut reader = SkillReader::new(&skills_root, &discover(&skills_root).unwrap(), 1000);
    let out = reader.quote(["/skills/big/SKILL.md"], Some(50));
    assert!(out.contains("[cut after 50 characters]"));
    assert_eq!(reader.left(), 0);
}

#[test]
fn test_opencode_config_restricts_skills_and_external_directory() {
    let none = opencode_config::<&str, &str>("m", true, &[], &[]);
    let perm_none = &none["agent"]["council"]["permission"];
    assert_eq!(perm_none["skill"], "deny");
    assert_eq!(perm_none["external_directory"], "deny");
    for denied in [
        "webfetch",
        "websearch",
        "codesearch",
        "task",
        "subagent",
        "question",
        "skill",
        "external_directory",
    ] {
        assert_eq!(perm_none[denied], "deny", "{denied}");
    }
    assert_eq!(perm_none["*"], "allow");
    assert!(perm_none.get("edit").is_none());

    let some = opencode_config("m", false, &["ponytail", "stop-slop"], &[] as &[&str]);
    let perm = &some["agent"]["council"]["permission"];
    assert_eq!(perm["edit"], "deny");
    assert_eq!(
        perm["skill"],
        json!({"*": "deny", "ponytail": "allow", "stop-slop": "allow"})
    );
    let mut expected_external = serde_json::Map::new();
    expected_external.insert("*".to_string(), json!("deny"));
    expected_external.insert(format!("{INSIDE}/*"), json!("allow"));
    expected_external.insert(format!("{INSIDE}/**"), json!("allow"));
    assert_eq!(perm["external_directory"], Value::Object(expected_external));

    let with_readable = opencode_config(
        "m",
        true,
        &["ponytail"],
        &["/run/council/documents", "/run/council/references"],
    );
    let perm = &with_readable["agent"]["council"]["permission"];
    let mut expected_external = serde_json::Map::new();
    expected_external.insert("*".to_string(), json!("deny"));
    for folder in [
        INSIDE,
        "/run/council/documents",
        "/run/council/references",
    ] {
        expected_external.insert(format!("{folder}/*"), json!("allow"));
        expected_external.insert(format!("{folder}/**"), json!("allow"));
    }
    assert_eq!(perm["external_directory"], Value::Object(expected_external));
    assert_eq!(with_readable["model"], "council/m");
    assert_eq!(with_readable["small_model"], "council/m");
    assert_eq!(
        with_readable["provider"]["council"]["options"]["baseURL"],
        "http://127.0.0.1:8099/v1"
    );
}

#[test]
fn test_bundled_skill_scripts_make_no_network_or_subprocess_calls() {
    let mut scripts = Vec::new();
    py_files(&root().join("skills"), &mut scripts);
    scripts.sort();
    let python = common::base::which("python3")
        .or_else(|| common::base::which("python"))
        .expect("python3 is required to parse bundled skill scripts");
    let script = r#"
import ast
import sys

network = {
    "aiohttp", "ftplib", "http", "httpx", "requests", "smtplib",
    "socket", "ssl", "subprocess", "urllib", "websockets",
}
for path in sys.argv[1:]:
    with open(path, encoding="utf-8") as file:
        tree = ast.parse(file.read(), filename=path)
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            names = [alias.name.split(".")[0] for alias in node.names]
        elif isinstance(node, ast.ImportFrom) and node.module:
            names = [node.module.split(".")[0]]
        else:
            continue
        bad = sorted(network & set(names))
        if bad:
            print(f"{path} imports {bad}", file=sys.stderr)
            sys.exit(1)
"#;
    let output = Command::new(python)
        .arg("-I")
        .arg("-c")
        .arg(script)
        .args(&scripts)
        .output()
        .expect("run python3");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
