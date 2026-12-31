use std::fs;
use std::ops::Deref;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ai_council::github::{Checks, GitHub};
use serde_json::{Value, json};
use tempfile::TempDir;

const REPO: &str = "lea/shop";

fn fake_program(dir: &Path) -> PathBuf {
    let program = dir.join("gh");
    let script = r#"#!/bin/sh
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
count=0
if [ -f "$here/count" ]; then count=$(cat "$here/count"); fi
n=$((count + 1))
printf '%s' "$n" > "$here/count"
mkdir -p "$here/calls/$n"
: > "$here/calls/$n/args"
for arg in "$@"; do
  printf '%s\n' "$arg" >> "$here/calls/$n/args"
done
input=0
for arg in "$@"; do
  if [ "$arg" = "--input" ]; then input=1; fi
done
if [ "$input" -eq 1 ]; then
  cat > "$here/calls/$n/body"
fi
ls -A . > "$here/calls/$n/cwd"
printf '%s' "${GH_PROMPT_DISABLED-}" > "$here/calls/$n/quiet"
printf '%s\n%s\n%s' "${GH_PROMPT_DISABLED-}" "${GH_NO_UPDATE_NOTIFIER-}" "${NO_COLOR-}" > "$here/calls/$n/env"
resp="$here/answers/$n"
if [ -e "$resp.kind" ]; then
  kind=$(cat "$resp.kind")
  if [ "$kind" = "raw" ]; then
    cat "$resp"
    printf '\n'
  else
    slurp=0
    for arg in "$@"; do
      if [ "$arg" = "--slurp" ]; then slurp=1; fi
    done
    if [ "$slurp" -eq 1 ]; then
      printf '['
      cat "$resp"
      printf ']\n'
    else
      cat "$resp"
      printf '\n'
    fi
  fi
fi
cat "$here/stderr" >&2
exit "$(cat "$here/code")"
"#;
    fs::write(&program, script).expect("write fake gh");
    let mut permissions = fs::metadata(&program).expect("metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&program, permissions).expect("chmod fake gh");
    program
}

struct Call {
    args: Vec<String>,
    path: String,
    body: Option<Value>,
    cwd: Vec<String>,
    quiet: String,
    env: Vec<String>,
}

struct Gh {
    github: GitHub,
    dir: TempDir,
}

impl Gh {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("create temporary folder");
        let program = fake_program(dir.path());
        let github = GitHub::new(program.to_string_lossy().into_owned(), 5.0);
        Self { github, dir }
    }

    fn answers(&self, answers: &[Option<Value>]) {
        self.answers_with(answers, 0, "");
    }

    fn answers_with(&self, answers: &[Option<Value>], code: i32, stderr: &str) {
        let folder = self.dir.path().join("answers");
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("clear answers");
        }
        fs::create_dir_all(&folder).expect("create answers folder");
        fs::write(self.dir.path().join("code"), code.to_string()).expect("write code");
        fs::write(self.dir.path().join("stderr"), stderr).expect("write stderr");
        for (index, answer) in answers.iter().enumerate() {
            let Some(answer) = answer else { continue };
            let base = folder.join((index + 1).to_string());
            match answer {
                Value::String(text) => {
                    fs::write(&base, text).expect("write raw answer");
                    fs::write(base.with_extension("kind"), "raw").expect("write kind");
                }
                other => {
                    fs::write(&base, serde_json::to_string(other).expect("encode answer"))
                        .expect("write json answer");
                    fs::write(base.with_extension("kind"), "json").expect("write kind");
                }
            }
        }
    }

    fn calls(&self) -> Vec<Call> {
        let count_file = self.dir.path().join("count");
        if !count_file.exists() {
            return Vec::new();
        }
        let count: usize = fs::read_to_string(count_file)
            .expect("read count")
            .trim()
            .parse()
            .expect("parse count");
        let mut calls = Vec::new();
        for number in 1..=count {
            let folder = self.dir.path().join("calls").join(number.to_string());
            let args_text = fs::read_to_string(folder.join("args")).expect("read args");
            let mut args: Vec<String> = args_text.split('\n').map(str::to_string).collect();
            if args.last().is_some_and(String::is_empty) {
                args.pop();
            }
            let path = args
                .iter()
                .skip(1)
                .find(|argument| *argument == "user" || argument.starts_with("repos/"))
                .cloned()
                .unwrap_or_default();
            let body_file = folder.join("body");
            let body = body_file.exists().then(|| {
                serde_json::from_str(&fs::read_to_string(body_file).expect("read body"))
                    .expect("parse body")
            });
            let cwd = fs::read_to_string(folder.join("cwd"))
                .expect("read cwd")
                .lines()
                .map(str::to_string)
                .collect();
            let quiet = fs::read_to_string(folder.join("quiet")).expect("read quiet");
            let env = fs::read_to_string(folder.join("env"))
                .expect("read env")
                .lines()
                .map(str::to_string)
                .collect();
            calls.push(Call {
                args,
                path,
                body,
                cwd,
                quiet,
                env,
            });
        }
        calls
    }

    fn asked(&self) -> Vec<(String, String, Option<Value>)> {
        self.calls()
            .into_iter()
            .map(|call| {
                let index = call
                    .args
                    .iter()
                    .position(|argument| argument == "--method")
                    .expect("--method");
                (call.args[index + 1].clone(), call.path, call.body)
            })
            .collect()
    }
}

impl Deref for Gh {
    type Target = GitHub;

    fn deref(&self) -> &GitHub {
        &self.github
    }
}

fn pull(changes: Value) -> Value {
    let mut value = json!({
        "number": 7,
        "html_url": "https://github.com/lea/shop/pull/7",
        "state": "open",
        "merged_at": null,
        "head": {"sha": "abc", "ref": "feat/codes", "repo": {"id": 1}},
        "base": {"ref": "main", "repo": {"id": 1}},
        "mergeable": true
    });
    for (key, change) in changes.as_object().expect("changes object") {
        value[key] = change.clone();
    }
    value
}

fn review(id: i64, state: &str, login: &str, copilot: bool) -> Value {
    json!({
        "id": id,
        "state": state,
        "body": format!("body {id}"),
        "user": {"login": login},
        "is_copilot_code_review": copilot
    })
}

fn run(name: &str, status: &str, conclusion: Option<&str>) -> Value {
    json!({"name": name, "status": status, "conclusion": conclusion})
}

fn status(context: &str, state: &str) -> Value {
    json!({"context": context, "state": state})
}

fn with_field(mut value: Value, key: &str, field: Value) -> Value {
    value[key] = field;
    value
}

#[tokio::test]
async fn test_how_the_program_is_called() {
    let gh = Gh::new();
    gh.answers(&[
        Some(json!({"permissions": {"push": true}})),
        Some(json!({"login": "lea"})),
    ]);
    assert_eq!(gh.may_push(REPO).await.unwrap(), true);
    assert_eq!(gh.login().await.unwrap(), "lea");
    let calls = gh.calls();
    let call = &calls[0];
    assert_eq!(call.args[0], "api");
    assert_eq!(call.args[1], "--hostname");
    assert_eq!(call.args[2], "github.com");
    assert!(
        call.args
            .contains(&"X-GitHub-Api-Version: 2026-03-10".to_string())
    );
    assert_eq!(call.cwd, Vec::<String>::new());
    assert_eq!(call.quiet, "1");
    assert_eq!(
        call.env,
        vec!["1".to_string(), "1".to_string(), "1".to_string()]
    );
    assert_eq!(call.body, None);
    assert_eq!(
        gh.asked(),
        vec![
            ("GET".to_string(), "repos/lea/shop".to_string(), None),
            ("GET".to_string(), "user".to_string(), None),
        ]
    );
}

#[tokio::test]
async fn test_errors_are_explained() {
    let gh = Gh::new();
    let answer = json!({
        "message": "Validation Failed",
        "errors": [{"message": "No commits between main and x"}, "odd"]
    });
    gh.answers_with(&[Some(answer)], 1, "gh: Validation Failed (HTTP 422)\n");
    let error = gh.open(REPO, "x", "main", "t", "b").await.unwrap_err();
    assert_eq!(
        error.message,
        "Validation Failed; No commits between main and x; odd"
    );
    assert_eq!(error.status, Some(422));

    gh.answers_with(
        &[Some(json!("")), Some(json!(""))],
        1,
        "error connecting to api.github.com\n",
    );
    let error = gh.look(REPO, 7).await.unwrap_err();
    assert_eq!(error.message, "error connecting to api.github.com");
    assert_eq!(error.status, None);

    gh.answers_with(&[None, None, None], 4, "");
    let error = gh.look(REPO, 7).await.unwrap_err();
    assert!(error.message.contains("gh auth login"));

    let missing = gh.dir.path().join("missing");
    let error = GitHub::new(missing.to_string_lossy().into_owned(), 60.0)
        .look(REPO, 7)
        .await
        .unwrap_err();
    assert!(error.message.contains("install"));
}

#[tokio::test]
async fn test_a_program_that_hangs_is_killed() {
    let folder = tempfile::tempdir().expect("temp folder");
    let program = folder.path().join("gh");
    let pid_file = folder.path().join("pid");
    let script = format!(
        "#!/bin/sh\necho $$ > {}\nexec sleep 60\n",
        pid_file.display()
    );
    fs::write(&program, script).expect("write program");
    let mut permissions = fs::metadata(&program).expect("metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&program, permissions).expect("chmod");
    let error = GitHub::new(program.to_string_lossy().into_owned(), 0.5)
        .look(REPO, 7)
        .await
        .unwrap_err();
    assert!(error.message.contains("seconds"));
    let pid = fs::read_to_string(&pid_file)
        .expect("pid written")
        .trim()
        .to_string();
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
}

#[tokio::test]
async fn test_pull_requests() {
    let gh = Gh::new();
    let merged = pull(json!({
        "state": "closed",
        "merged_at": "2026-12-29T10:00:00Z",
        "mergeable": null
    }));
    gh.answers(&[
        Some(pull(json!({}))),
        Some(json!([merged])),
        Some(json!([])),
        Some(pull(json!({}))),
    ]);
    let opened = gh
        .open(REPO, "feat/codes", "main", "Add codes", "Text")
        .await
        .unwrap();
    assert_eq!(
        (
            opened.number,
            opened.open,
            opened.merged,
            opened.head.as_str()
        ),
        (7, true, false, "abc")
    );
    assert_eq!(
        (opened.branch.as_str(), opened.base.as_str(), opened.own),
        ("feat/codes", "main", true)
    );
    let found = gh.find(REPO, "feat/codes+1").await.unwrap().unwrap();
    assert_eq!(
        (found.open, found.merged, found.mergeable),
        (false, true, None)
    );
    assert!(gh.find(REPO, "x").await.unwrap().is_none());
    gh.look(REPO, 7).await.unwrap();
    let asked = gh.asked();
    assert_eq!(
        asked[0],
        (
            "POST".to_string(),
            "repos/lea/shop/pulls".to_string(),
            Some(json!({
                "head": "feat/codes",
                "base": "main",
                "title": "Add codes",
                "body": "Text"
            }))
        )
    );
    assert!(asked[1].1.contains("state=all"));
    assert!(asked[1].1.contains("head=lea%3Afeat%2Fcodes%2B1"));
    assert_eq!(asked[3].0, "GET");
    assert_eq!(asked[3].1, "repos/lea/shop/pulls/7");
}

#[tokio::test]
async fn test_checks() {
    let cases: Vec<(Vec<Value>, Vec<Value>, (Checks, Vec<String>))> = vec![
        (vec![], vec![], (Checks::None, vec![])),
        (
            vec![
                run("a", "completed", Some("success")),
                run("b", "completed", Some("skipped")),
            ],
            vec![],
            (Checks::Passed, vec![]),
        ),
        (
            vec![run("a", "completed", Some("success"))],
            vec![status("ci", "pending")],
            (Checks::Running, vec![]),
        ),
        (
            vec![run(
                "copilot-pull-request-reviewer",
                "completed",
                Some("failure"),
            )],
            vec![],
            (Checks::None, vec![]),
        ),
        (
            vec![run("a", "completed", Some("success"))],
            vec![status("ci", "something new")],
            (Checks::Running, vec![]),
        ),
        (
            vec![run("a", "in_progress", None)],
            vec![status("ci", "error")],
            (Checks::Failed, vec!["ci".to_string()]),
        ),
        (
            vec![
                run("b", "completed", Some("timed_out")),
                run("a", "completed", Some("failure")),
            ],
            vec![],
            (Checks::Failed, vec!["a".to_string(), "b".to_string()]),
        ),
    ];
    for (runs, states, expected) in cases {
        let gh = Gh::new();
        let status_pages: Vec<Value> = states
            .iter()
            .map(|state| json!({"statuses": [state.clone()]}))
            .collect();
        gh.answers(&[
            Some(json!({"check_runs": runs})),
            Some(Value::Array(status_pages)),
        ]);
        assert_eq!(gh.checks(REPO, "abc").await.unwrap(), expected);
    }
}

#[tokio::test]
async fn test_only_copilot_itself_counts_as_copilot() {
    let gh = Gh::new();
    gh.answers(&[Some(json!([
        review(1, "COMMENTED", "Copilot", false),
        review(2, "PENDING", "lea", true)
    ]))]);
    assert_eq!(gh.copilot_review(REPO, 7).await.unwrap(), None);
}

#[tokio::test]
async fn test_the_latest_review_of_copilot() {
    let gh = Gh::new();
    let reviews = json!([
        review(1, "COMMENTED", "lea", true),
        review(2, "COMMENTED", "lea", true),
        review(3, "COMMENTED", "lea", false)
    ]);
    let note = json!({
        "id": 5,
        "pull_request_review_id": 2,
        "html_url": "u",
        "path": "a.py",
        "body": "Wrong",
        "copilot_code_review_severity": "high"
    });
    let others = vec![
        with_field(
            with_field(note.clone(), "id", json!(7)),
            "pull_request_review_id",
            json!(1),
        ),
        with_field(
            with_field(note.clone(), "id", json!(8)),
            "pull_request_review_id",
            json!(3),
        ),
    ];
    let mut second = with_field(note.clone(), "id", json!(6));
    second["line"] = json!(null);
    second["original_line"] = json!(9);
    let mut first = note.clone();
    first["line"] = json!(3);
    let mut comments = vec![first, second];
    comments.extend(others);
    gh.answers(&[Some(reviews), Some(Value::Array(comments))]);
    let found = gh.copilot_review(REPO, 7).await.unwrap().unwrap();
    assert_eq!(found.body, "body 2");
    assert_eq!(
        found
            .comments
            .iter()
            .map(|comment| (
                comment.id,
                comment.path.clone(),
                comment.line,
                comment.severity.clone()
            ))
            .collect::<Vec<_>>(),
        vec![
            (5, "a.py".to_string(), Some(3), Some("high".to_string())),
            (6, "a.py".to_string(), Some(9), Some("high".to_string())),
        ]
    );
    assert!(
        gh.asked()[1]
            .1
            .starts_with("repos/lea/shop/pulls/7/comments")
    );
}

#[tokio::test]
async fn test_a_problem_that_copilot_only_names_in_its_summary() {
    let gh = Gh::new();
    let body = "<!-- ccr-overview-v2 -->\n\n### Needs a closer look\n\nThe template is ignored if a < 3 > b.\n\n**No open issues**\n\n<details open>\n<summary><strong>What changed</strong></summary>\n\n| File | a.py |\nThe key is never checked.\n</details>\n\n<sub>Review effort: Lite</sub>";
    gh.answers(&[Some(json!([with_field(
        review(1, "COMMENTED", "lea", true),
        "body",
        json!(body)
    )]))]);
    assert_eq!(
        gh.copilot_review(REPO, 7).await.unwrap().unwrap().body,
        "### Needs a closer look\nThe template is ignored if a < 3 > b.\n**No open issues**\nWhat changed\n| File | a.py |\nThe key is never checked.\nReview effort: Lite"
    );
}

const REFUSED: &str = "Copilot was unable to review this pull request because the user has insufficient remaining quota.";

#[tokio::test]
async fn test_copilot_refuses() {
    let cases: Vec<(&[&str], bool, &str)> = vec![
        (&[REFUSED], true, REFUSED),
        (
            &["The guard is missing.", REFUSED],
            false,
            "The guard is missing.",
        ),
        (&[REFUSED, "All fine."], false, "All fine."),
        (
            &["If x is None, Copilot was unable to review."],
            false,
            "If x is None, Copilot was unable to review.",
        ),
    ];
    for (bodies, refused, body) in cases {
        let gh = Gh::new();
        let reviews: Vec<Value> = bodies
            .iter()
            .enumerate()
            .map(|(index, body)| {
                with_field(
                    review(index as i64, "COMMENTED", "lea", true),
                    "body",
                    json!(body),
                )
            })
            .collect();
        gh.answers(&[Some(Value::Array(reviews)), Some(json!([]))]);
        let found = gh.copilot_review(REPO, 7).await.unwrap().unwrap();
        assert_eq!((found.refused, found.body.as_str()), (refused, body));
    }
}

#[tokio::test]
async fn test_a_review_without_a_summary() {
    let gh = Gh::new();
    gh.answers(&[Some(json!([with_field(
        review(1, "COMMENTED", "lea", true),
        "body",
        Value::Null
    )]))]);
    assert_eq!(gh.copilot_review(REPO, 7).await.unwrap().unwrap().body, "");
}

#[tokio::test]
async fn test_people_who_object() {
    let gh = Gh::new();
    let mut deleted = review(8, "CHANGES_REQUESTED", "lea", false);
    deleted["user"] = Value::Null;
    gh.answers(&[Some(json!([
        review(1, "CHANGES_REQUESTED", "max", false),
        review(2, "CHANGES_REQUESTED", "eva", false),
        review(3, "APPROVED", "max", false),
        review(4, "COMMENTED", "eva", false),
        review(5, "CHANGES_REQUESTED", "Copilot", true),
        review(6, "CHANGES_REQUESTED", "bob", false),
        with_field(review(7, "COMMENTED", "lea", false), "user", Value::Null),
        deleted
    ]))]);
    assert_eq!(
        gh.objections(REPO, 7).await.unwrap(),
        vec!["a deleted account", "bob", "eva"]
    );
}

#[tokio::test]
async fn test_a_review_is_requested_with_its_effort() {
    let gh = Gh::new();
    gh.answers(&[
        Some(json!({"state": "PENDING"})),
        Some(json!({"state": "PENDING"})),
    ]);
    gh.request_copilot(REPO, 7, Some("lite")).await.unwrap();
    gh.request_copilot(REPO, 7, None).await.unwrap();
    let path = "repos/lea/shop/pulls/7/copilot-code-review";
    assert_eq!(
        gh.asked(),
        vec![
            (
                "POST".to_string(),
                path.to_string(),
                Some(json!({"review_effort": "lite"}))
            ),
            ("POST".to_string(), path.to_string(), Some(json!({}))),
        ]
    );
}

#[tokio::test]
async fn test_a_review_that_is_already_on_its_way() {
    let gh = Gh::new();
    gh.answers_with(
        &[Some(json!({"message": "pending"}))],
        1,
        "gh: pending (HTTP 409)\n",
    );
    gh.request_copilot(REPO, 7, Some("lite")).await.unwrap();
}

#[tokio::test]
async fn test_no_review_possible() {
    let gh = Gh::new();
    gh.answers_with(
        &[Some(json!({"message": "no quota"}))],
        1,
        "gh: no quota (HTTP 422)\n",
    );
    let error = gh.request_copilot(REPO, 7, Some("lite")).await.unwrap_err();
    assert!(error.message.contains("no quota"));
    assert_eq!(error.status, Some(422));
}

#[tokio::test]
async fn test_merging() {
    let gh = Gh::new();
    gh.answers(&[Some(json!({"merged": true})), Some(json!({"id": 1}))]);
    gh.merge(REPO, 7, "abc", "Reviewed-by: Kurt").await.unwrap();
    gh.comment(REPO, 7, "Looks good").await.unwrap();
    assert_eq!(
        gh.asked(),
        vec![
            (
                "PUT".to_string(),
                "repos/lea/shop/pulls/7/merge".to_string(),
                Some(json!({
                    "merge_method": "merge",
                    "sha": "abc",
                    "commit_message": "Reviewed-by: Kurt"
                }))
            ),
            (
                "POST".to_string(),
                "repos/lea/shop/issues/7/comments".to_string(),
                Some(json!({"body": "Looks good"}))
            ),
        ]
    );
}

#[tokio::test]
async fn test_something_newer_is_never_merged() {
    let gh = Gh::new();
    gh.answers_with(
        &[Some(json!({"message": "Head branch was modified"}))],
        1,
        "gh: Head branch was modified (HTTP 409)\n",
    );
    let error = gh.merge(REPO, 7, "abc", "m").await.unwrap_err();
    assert_eq!(error.status, Some(409));
}

#[tokio::test]
async fn test_a_pull_request_from_a_fork() {
    for repo in [Value::Null, json!({"id": 2})] {
        let gh = Gh::new();
        gh.answers(&[Some(pull(json!({
            "head": {"sha": "abc", "ref": "feat/codes", "repo": repo}
        })))]);
        assert!(!gh.look(REPO, 7).await.unwrap().own);
    }
}

#[tokio::test]
async fn test_whether_a_branch_contains_a_commit() {
    let gh = Gh::new();
    gh.answers(&[
        Some(json!({"ahead_by": 0, "behind_by": 3})),
        Some(json!({"ahead_by": 2, "behind_by": 0})),
    ]);
    assert_eq!(gh.contains(REPO, "release/1", "abc").await.unwrap(), true);
    assert_eq!(gh.contains(REPO, "main", "abc").await.unwrap(), false);
    let asked = gh.asked();
    assert_eq!(asked[0].0, "GET");
    assert_eq!(
        asked[0].1,
        "repos/lea/shop/compare/release%2F1...abc?per_page=1"
    );
}

#[tokio::test]
async fn test_a_commit_that_github_does_not_know() {
    for (status, known) in [(404, true), (500, false)] {
        let gh = Gh::new();
        gh.answers_with(
            &[Some(json!({"message": "x"}))],
            1,
            &format!("gh: x (HTTP {status})\n"),
        );
        if known {
            assert_eq!(gh.contains(REPO, "main", "abc").await.unwrap(), false);
        } else {
            assert!(gh.contains(REPO, "main", "abc").await.is_err());
        }
    }
}

#[tokio::test]
async fn test_whether_something_was_said_already() {
    let gh = Gh::new();
    let said = json!([
        {"body": "Hello"},
        {"body": null},
        {"body": "Approved <!-- t-1 -->"}
    ]);
    gh.answers(&[Some(said.clone()), Some(said)]);
    assert!(gh.commented(REPO, 7, "<!-- t-1 -->").await.unwrap());
    assert!(!gh.commented(REPO, 7, "<!-- t-2 -->").await.unwrap());
    assert!(
        gh.asked()[0]
            .1
            .starts_with("repos/lea/shop/issues/7/comments")
    );
}
