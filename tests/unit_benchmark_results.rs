mod common;

use std::fs::{self, OpenOptions};
use std::io::Write;

use ai_council::benchmark::results::{Result, append, compare, interval, read};
use ai_council::models::parse;
use serde_json::Value;

fn result(task: &str, setup: &str, run: i64, solved: bool) -> Result {
    Result {
        task: task.to_string(),
        setup: setup.to_string(),
        run,
        at: 1.0,
        solved,
        delivered: true,
        ..Default::default()
    }
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/benchmark/reference.json")).unwrap()
}

fn parsed_results(value: &Value) -> Vec<Result> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| parse::<Result>(item.clone()).expect("valid result"))
        .collect()
}

fn rows(text: &str, title: &str) -> Vec<Vec<String>> {
    let lines: Vec<&str> = text.split('\n').collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with(&format!("| {title} ")))
        .expect("table");
    let mut found = Vec::new();
    for line in &lines[at + 2..] {
        if !line.starts_with('|') {
            break;
        }
        found.push(
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect(),
        );
    }
    found
}

fn cells(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn test_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("new").join("results.jsonl");
    assert_eq!(read(&file).unwrap(), Vec::<Result>::new());
    let mut second_result = result("cache", "alone", 2, true);
    second_result.detail = "ü\nx".to_string();
    let first = result("cache", "alone", 1, true);
    let second = second_result;
    let again = result("cache", "alone", 1, false);
    append(&file, &first).unwrap();
    append(&file, &second).unwrap();
    append(&file, &again).unwrap();
    assert_eq!(read(&file).unwrap(), vec![again.clone(), second.clone()]);
    {
        let mut handle = OpenOptions::new().append(true).open(&file).unwrap();
        handle.write_all(b"{\"task\": \"cut o").unwrap();
    }
    assert_eq!(read(&file).unwrap(), vec![again.clone(), second.clone()]);
    let third = result("cache", "alone", 3, true);
    append(&file, &third).unwrap();
    assert_eq!(
        read(&file).unwrap(),
        vec![again.clone(), second.clone(), third.clone()]
    );
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{{}}\n{text}")).unwrap();
    let error = read(&file).unwrap_err();
    assert!(error.contains('1'), "{error}");
    assert!(error.starts_with("line 1:"), "{error}");
}

#[test]
fn test_reference_result_lines() {
    let data = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("results.jsonl");
    let mut expected_lines = Vec::new();
    for item in data["lines"].as_array().unwrap() {
        let parsed = parse::<Result>(item["result"].clone()).expect("valid fixture result");
        assert_eq!(
            serde_json::to_string(&parsed).unwrap(),
            item["json"].as_str().unwrap()
        );
        append(&file, &parsed).unwrap();
        expected_lines.push(item["json"].as_str().unwrap().to_string());
    }
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        expected_lines.join("\n") + "\n"
    );
    let read_back = read(&file).unwrap();
    assert_eq!(read_back.len(), 5);
    assert!(!read_back[0].solved);
    assert_eq!(read_back[0].run, 1);
}

#[test]
fn test_interval() {
    for (solved, runs, low, high) in [
        (0, 0, 0.0, 1.0),
        (0, 10, 0.0, 0.278),
        (10, 10, 0.722, 1.0),
        (14, 19, 0.512, 0.882),
        (1, 2, 0.095, 0.905),
    ] {
        let (got_low, got_high) = interval(solved, runs);
        assert!((got_low - low).abs() < 0.001, "{solved}/{runs}: {got_low}");
        assert!((got_high - high).abs() < 0.001, "{solved}/{runs}: {got_high}");
    }
    let data = fixture();
    for item in data["intervals"].as_array().unwrap() {
        let (got_low, got_high) = interval(
            item["solved"].as_i64().unwrap(),
            item["runs"].as_i64().unwrap(),
        );
        assert!((got_low - item["low"].as_f64().unwrap()).abs() < 1e-12);
        assert!((got_high - item["high"].as_f64().unwrap()).abs() < 1e-12);
    }
}

#[test]
fn test_nothing_yet() {
    assert_eq!(
        compare(Vec::<Result>::new(), &["alone"]),
        "No results yet.\n"
    );
}

#[test]
fn test_the_summary() {
    let data = fixture();
    let results = parsed_results(&data["summary"]["results"]);
    let setups: Vec<&str> = data["summary"]["setups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|setup| setup.as_str().unwrap())
        .collect();
    let text = compare(&results, &setups);
    assert_eq!(text, data["summary"]["text"].as_str().unwrap());
    let table = rows(&text, "Setup");
    let office = &table[0];
    let alone = &table[1];
    let other = &table[2];
    assert_eq!(
        office,
        &cells(&[
            "office", "1 of 1 (100 %)", "21-100 %", "0", "0 of 0", "0.0", "1.0", "34 k", "3.5 min",
            "5.0", "2.0", "0.0",
        ])
    );
    assert_eq!(
        alone,
        &cells(&[
            "alone", "2 of 4 (50 %)", "15-85 %", "1", "1 of 2", "0.8", "0.0", "600 k", "22 s",
            "0.0", "0.0", "0.2",
        ])
    );
    assert_eq!(other[0], "other");
    assert_eq!(other[7], "812");
    assert_eq!(
        rows(&text, "Task"),
        vec![cells(&["cache", "1 of 1", "2 of 4", "1 of 1"])]
    );
    assert!(text.contains("- cache, alone, run 3: 2 failed 1 passed\n"));
    let long = text
        .split('\n')
        .find(|line| line.contains("run 4"))
        .expect("run 4 line");
    assert!(long.chars().count() < 240);
    assert!(text.ends_with('\n'));
    assert!(!text.contains("none"));
}

#[test]
fn test_what_can_be_said() {
    let good: Vec<Result> = (0..20)
        .map(|n| result(&format!("t{n:02}"), "a", 1, true))
        .collect();
    let bad: Vec<Result> = (0..20)
        .map(|n| result(&format!("t{n:02}"), "b", 1, false))
        .collect();
    let close: Vec<Result> = (0..20)
        .map(|n| result(&format!("t{n:02}"), "b", 1, n > 1))
        .collect();
    let good_and_bad: Vec<Result> = good.iter().chain(bad.iter()).cloned().collect();
    let good_and_close: Vec<Result> = good.iter().chain(close.iter()).cloned().collect();
    let good_and_partial: Vec<Result> = good.iter().chain(bad[1..].iter()).cloned().collect();
    assert!(!compare(&good_and_bad, &[]).contains("Nothing is certain yet"));
    assert!(compare(&good_and_close, &[]).contains("Nothing is certain yet: the ranges overlap."));
    assert!(!compare(&good, &[]).contains("Nothing is certain yet"));
    let unequal = "Not every setup worked on the same tasks as often, so the numbers cannot be compared directly.";
    assert!(!compare(&good_and_bad, &[]).contains(unequal));
    assert!(!compare(&good, &[]).contains(unequal));
    assert!(compare(&good_and_partial, &[]).starts_with(unequal));
    let text = compare(&good_and_bad, &[]);
    let names: Vec<String> = rows(&text, "Task")
        .into_iter()
        .map(|row| row[0].clone())
        .collect();
    assert_eq!(names.len(), 20);
    let sorted = {
        let mut copy = names.clone();
        copy.sort();
        copy
    };
    assert_eq!(names, sorted);

    let data = fixture();
    for case in data["certainty"].as_array().unwrap() {
        let results = parsed_results(&case["results"]);
        assert_eq!(
            compare(&results, &[]),
            case["text"].as_str().unwrap(),
            "{}",
            case["name"].as_str().unwrap()
        );
    }
}

#[test]
fn test_a_task_that_a_setup_never_had() {
    let text = compare(
        vec![
            result("b", "alone", 1, true),
            result("a", "office", 1, true),
        ],
        &[],
    );
    assert_eq!(
        rows(&text, "Task"),
        vec![
            cells(&["a", "-", "1 of 1"]),
            cells(&["b", "1 of 1", "-"])
        ]
    );
}

#[test]
fn test_foreign_text_does_not_break_the_report() {
    let mut foreign = result("cache", "alone", 1, false);
    foreign.detail = "a | b\x1b[31m\x00c".to_string();
    let text = compare(vec![foreign], &[]);
    assert!(!text.contains('\x1b'));
    assert!(!text.contains('\0'));
}
