//! `ai-council start`: a talk, and then work without the person.

mod common;

use std::collections::VecDeque;
use std::fs;

use ai_council::cli::start::{Choices, Terminal, choices, look};
use ai_council::models::DataPolicy;
use ai_council::outline::{Outline, Person};
use common::base;

struct Lea {
    answers: VecDeque<String>,
    asked: Vec<String>,
}

impl Lea {
    fn new(answers: &[&str]) -> Self {
        Lea {
            answers: answers.iter().map(|answer| (*answer).to_string()).collect(),
            asked: Vec::new(),
        }
    }
}

impl Person for Lea {
    fn say(&mut self, _text: &str) {}

    fn ask(&mut self, question: &str, _suggestion: &str) -> String {
        self.asked.push(question.to_string());
        self.answers.pop_front().expect("an answer")
    }

    fn show(&mut self, _outline: &Outline) {}
}

#[test]
fn test_all_ways_for_a_result() {
    let (folder, db) = base::db();
    let source = folder.path().join("project");
    let mut lea = Lea::new(&["1", "3", "2"]);
    let found: Choices = choices(&db, &source, &mut lea, false).expect("choices");
    assert_eq!(found.result, "github");
    assert!(found.copilot);
    assert_eq!(found.data, DataPolicy::ExternalAllowed);

    let mut lea = Lea::new(&["2", "2"]);
    let again = choices(&db, &source, &mut lea, true).expect("choices again");
    assert_eq!(again.result, "later");
    assert_eq!(again.data, DataPolicy::LocalOnly);
    assert!(!lea.asked[1].contains("GitHub"));
}

#[tokio::test]
async fn test_look_keeps_the_committed_project_and_references_and_leaves_no_clone() {
    let (_root, mut settings) = base::settings_fixture();
    let folder = tempfile::tempdir().expect("temporary folder");
    let source = base::init_repo(
        &folder.path().join("source"),
        &[("app.py", "x = 1\n"), ("AGENTS.md", "rules\n")],
    );
    base::git(&source, &["config", "user.name", "Lea"]);
    base::git(&source, &["config", "user.email", "lea@example.org"]);
    fs::write(source.join("secret.txt"), "not committed").expect("write untracked file");
    let old = folder.path().join("old");
    fs::create_dir_all(&old).expect("create reference");
    fs::write(old.join("README.md"), "It adds numbers.").expect("write reference readme");
    fs::write(old.join("add.py"), "def add(): ...").expect("write reference program");
    fs::write(old.join(".env"), "PASSWORD=x").expect("write reference secret");
    settings.slice = base::slice();
    let tools: Vec<String> = Vec::new();
    let (commit, text) = tokio::task::LocalSet::new()
        .run_until(look(&settings, &source, &tools, &[old]))
        .await
        .expect("look at the project");
    assert!(!commit.is_empty());
    assert!(text.contains("app.py") && !text.contains("secret.txt"));
    assert!(text.contains("/references/old/add.py"));
    assert!(text.contains("It adds numbers.") && !text.contains("PASSWORD"));
    assert_eq!(
        fs::read_dir(settings.worktrees())
            .expect("worktrees folder")
            .count(),
        0,
        "the clone for the talk is gone"
    );
}

#[test]
fn test_the_person_sees_that_the_model_is_at_it() {
    let terminal = Terminal::new(Vec::<String>::new());
    let waiting = terminal.waiting();
    waiting.heard(6000);
    let out = terminal.output();
    assert!(out.contains("One moment"));
    assert!(out.contains("0 s, about 1000 words"));
}

// deferred: tests/integration/test_start.py::test_a_talk_becomes_a_job: needs cli::main
// deferred: tests/integration/test_start.py::test_a_reference_is_part_of_the_talk_and_of_the_job: needs cli::main
// deferred: tests/integration/test_start.py::test_a_folder_with_logins_is_refused_before_the_talk: needs cli::main
// deferred: tests/integration/test_start.py::test_who_may_see_a_project_is_asked_only_once: needs cli::main
// deferred: tests/integration/test_start.py::test_nothing_happens_if_the_person_stops: needs cli::main
// deferred: tests/integration/test_start.py::test_the_result_becomes_a_branch_if_the_person_agreed: needs cli::main
// deferred: tests/integration/test_start.py::test_a_virtual_environment_is_found_if_the_sandboxes_may_see_it: needs cli::main
// deferred: tests/integration/test_start.py::test_mistakes_show_up_before_the_talk: needs cli::main
// deferred: tests/integration/test_start.py::test_answers_survive_a_model_that_is_away: needs cli::main
// deferred: tests/integration/test_start.py::test_without_fhnw_there_is_no_talk: needs cli::main
