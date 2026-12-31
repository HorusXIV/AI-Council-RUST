mod common;

use ai_council::cli::office::{self, ScreenOptions, WatchError, WatchOptions};
use ai_council::models::{JobState, MessageType, Role, TaskKind, TaskState as S};
use common::base;
use ai_council::web::model::{
    EventView, JobView, MessageView, OfficeView, ProviderView, PullView, State, TaskView,
    WorkerView,
};

const NOW: f64 = 1_800_000_000.0;

fn job(id: &str, state: JobState, objective: &str) -> JobView {
    JobView {
        id: id.to_string(),
        project: "shop".to_string(),
        objective: objective.to_string(),
        state,
        created_at: NOW - 600.0,
        deadline: None,
        done: 2,
        total: 5,
        branch: "b".to_string(),
    }
}

fn task(id: &str, state: S, title: &str, reason: &str) -> TaskView {
    TaskView {
        id: id.to_string(),
        job_id: "j-1".to_string(),
        parent_id: None,
        depth: 0,
        kind: TaskKind::Implement,
        role: Role::JuniorDeveloper,
        title: title.to_string(),
        state,
        reason: reason.to_string(),
        agent_id: None,
        attempts: 1,
        max_attempts: 3,
        depends_on: Vec::new(),
        created_at: NOW,
        updated_at: NOW,
        helped: false,
    }
}

fn worker(id: &str, task_id: Option<&str>) -> WorkerView {
    WorkerView {
        id: id.to_string(),
        role: Role::JuniorDeveloper,
        provider: "planet-express".to_string(),
        model: "m".to_string(),
        extra: false,
        task_id: task_id.map(str::to_string),
        since: if task_id.is_some() {
            Some(NOW - 180.0)
        } else {
            None
        },
        requests: 7,
        tokens: 54321,
        turns: 0,
        unread: 0,
    }
}

fn message(n: i64, body: &str) -> MessageView {
    MessageView {
        id: format!("m-{n}"),
        at: NOW,
        job_id: "j-1".to_string(),
        task_id: "t-1".to_string(),
        sender: "ada".to_string(),
        recipient: "iris".to_string(),
        r#type: MessageType::Question,
        body: body.to_string(),
        reply_to: None,
        read: true,
    }
}

fn event(n: i64, text: &str, level: &str) -> EventView {
    EventView {
        seq: n,
        at: NOW,
        text: if text.is_empty() {
            format!("event {n}")
        } else {
            text.to_string()
        },
        level: level.to_string(),
        job_id: None,
        task_id: None,
    }
}

fn state() -> State {
    State {
        now: NOW,
        office: OfficeView {
            state: "open".to_string(),
            pressure: None,
        },
        jobs: Vec::new(),
        tasks: Vec::new(),
        workers: Vec::new(),
        providers: Vec::new(),
        speed: Default::default(),
        messages: Vec::new(),
        events: Vec::new(),
        pulls: Vec::new(),
    }
}

fn shown(state: &State, height: i64, width: usize, styles: bool) -> String {
    office::screen_with(
        state,
        height,
        &ScreenOptions {
            width,
            colors: styles,
        },
    )
}

fn line<'a>(text: &'a str, part: &str) -> &'a str {
    let found: Vec<&str> = text.split('\n').filter(|line| line.contains(part)).collect();
    assert_eq!(found.len(), 1, "expected one line with {part:?} in {text:?}");
    found[0]
}

#[test]
fn test_an_empty_office() {
    let text = shown(&state(), 60, 110, false);
    assert!(text.starts_with("The office is open"));
    assert!(text.split('\n').count() < 4);
    let mut closed = state();
    closed.office = OfficeView {
        state: "closed".to_string(),
        pressure: Some("too little memory".to_string()),
    };
    let closed_text = shown(&closed, 60, 110, false);
    assert!(closed_text.contains("closed"));
    assert!(closed_text.contains("too little memory"));
}

#[test]
fn test_everything_has_its_place() {
    let mut s = state();
    s.jobs = vec![
        job("j-old", JobState::Finished, "Old work"),
        job("j-1", JobState::Active, "Add a cache\nwith more lines"),
    ];
    s.tasks = vec![
        task("t-1", S::Running, "Write the cache", ""),
        task("t-2", S::NeedsHelp, "Write the tests", "no idea"),
        task("t-3", S::Ready, "Later", ""),
    ];
    s.workers = vec![worker("ada", Some("t-1")), worker("iris", None)];
    s.providers = vec![
        ProviderView {
            name: "planet-express".to_string(),
            reach: ai_council::security::policy::Reach::Fhnw,
            state: "available".to_string(),
            detail: String::new(),
            next_try: None,
            reset_known: false,
            limit: Some(8),
            in_flight: 3,
            waiting: 0,
            speed: Some(61.7),
            normal_speed: None,
            requests_24h: 0,
            left: Vec::new(),
            tokens_24h: 0,
        },
        ProviderView {
            name: "codex".to_string(),
            reach: ai_council::security::policy::Reach::External,
            state: "waiting".to_string(),
            detail: String::new(),
            next_try: None,
            reset_known: false,
            limit: None,
            in_flight: 0,
            waiting: 0,
            speed: None,
            normal_speed: None,
            requests_24h: 0,
            left: vec!["5 hours: 60% left".to_string()],
            tokens_24h: 0,
        },
    ];
    s.messages = vec![message(1, "Which size?\nsecond line")];
    s.events = vec![event(1, "ada started", "info")];
    s.pulls = vec![
        PullView {
            job_id: "j-1".to_string(),
            number: Some(12),
            url: String::new(),
            title: "feat: cache".to_string(),
            needs_person: false,
            over: false,
            doing: "waits for Copilot".to_string(),
            note: String::new(),
        },
        PullView {
            job_id: "j-0".to_string(),
            number: Some(11),
            url: String::new(),
            title: "old one".to_string(),
            needs_person: false,
            over: true,
            doing: "merged".to_string(),
            note: String::new(),
        },
    ];
    let text = shown(&s, 60, 110, false);
    assert!(text.contains("1 at work"));
    assert!(!text.replace("ada -> iris", "").contains("iris"));
    let active = line(&text, "j-1 ");
    assert!(active.contains("shop"));
    assert!(active.contains("Add a cache"));
    assert!(active.contains("2/5"));
    assert!(active.contains("10 min ago"));
    assert!(!text.contains("with more lines"));
    assert!(!text.contains("second line"));
    assert!(text.find("Add a cache").unwrap() < text.find("Old work").unwrap());
    let pull_line = line(&text, "#12");
    assert!(pull_line.contains("waits for Copilot"));
    assert!(!text.contains("old one"));
    let work_line = line(&text, "54321");
    assert!(work_line.contains("Write the cache"));
    let wait_line = line(&text, "t-2");
    assert!(wait_line.contains("no idea"));
    assert!(!text.contains("Later"));
    let provider_line = line(&text, "planet-express");
    assert!(provider_line.contains("3/8"));
    assert!(text.contains("62 tokens/s"));
    assert!(line(&text, "codex").contains("60% left"));
    assert!(line(&text, "ada -> iris").contains("Which size?"));
    assert!(text.contains("ada started"));
}

#[test]
fn test_what_a_senior_helps_with_needs_nobody_else() {
    let mut s = state();
    s.jobs = vec![job("j-1", JobState::Active, "Add a cache")];
    let mut first = task("t-1", S::NeedsHelp, "Part 1", "stuck");
    first.helped = true;
    s.tasks = vec![first, task("t-2", S::NeedsHelp, "Part 2", "stuck")];
    let text = shown(&s, 60, 110, false);
    assert!(text.contains("Part 2"));
    assert!(!text.contains("Part 1"));
}

#[test]
fn test_it_always_fits() {
    let mut s = state();
    s.jobs = (0..20)
        .map(|n| job(&format!("j-{n}"), JobState::Active, &"x".repeat(300)))
        .collect();
    s.tasks = (0..20)
        .map(|n| task(&format!("t-{n}"), S::NeedsHelp, &"y".repeat(300), &"z".repeat(300)))
        .collect();
    s.workers = (0..20)
        .map(|n| worker(&format!("ada-{n}"), Some(&format!("t-{n}"))))
        .collect();
    s.messages = (0..100).map(|n| message(n, "Which size?\nsecond line")).collect();
    s.events = (0..100).map(|n| event(n, "", "info")).collect();
    for height in [10, 24, 50, 80, 200, 300] {
        for width in [60, 110, 200] {
            let text = shown(&s, height, width, false);
            let lines: Vec<&str> = text.split('\n').collect();
            assert!(
                lines.len() <= height as usize
                    && lines.iter().all(|line| line.chars().count() <= width),
                "height {height} width {width}"
            );
        }
    }
    let text = shown(&s, 100, 110, false);
    assert!(text.contains("more"));
    assert!(text.contains("event 99"));
    assert!(!text.contains("event 0 "));
    for n in 0..20 {
        assert!(text.contains(&format!("ada-{n} ")));
    }
}

#[test]
fn test_foreign_text_is_only_text() {
    let mut s = state();
    s.jobs = vec![job(
        "j-1",
        JobState::Active,
        "[red]a[/red] [/x] \x1b[31mb\tc",
    )];
    s.events = vec![event(1, "[bold]d\x07", "info")];
    let text = shown(&s, 60, 110, false);
    assert!(text.contains("[red]a[/red] [/x]"));
    assert!(text.contains("[bold]d"));
    assert!(!text.contains('\x1b'));
    assert!(!text.contains('\x07'));
}

#[test]
fn test_colours() {
    let mut s = state();
    s.office = OfficeView {
        state: "stopped".to_string(),
        pressure: None,
    };
    s.events = vec![event(1, "it broke", "bad")];
    let saved = std::env::var_os("NO_COLOR");
    // The test environment may set NO_COLOR; a terminal without it gets colours.
    unsafe {
        std::env::remove_var("NO_COLOR");
    }
    let text = shown(&s, 60, 110, true);
    if let Some(value) = saved {
        unsafe {
            std::env::set_var("NO_COLOR", value);
        }
    }
    assert!(text.contains("\x1b[31mstopped"));
    assert!(text.contains("\x1b[31mit broke"));
}

#[test]
fn test_finished_jobs_leave_one_by_one() {
    let mut s = state();
    let mut jobs = vec![job("j-now", JobState::Active, "Add a cache")];
    for n in 0..9 {
        jobs.push(job(&format!("j-{n}"), JobState::Finished, "old"));
    }
    s.jobs = jobs;
    let text = shown(&s, 8, 110, false);
    assert_eq!(text.split('\n').count(), 8);
    assert!(text.contains("j-now"));
    assert!(text.contains("j-0"));
    assert!(text.contains("... 5 more"));
}

#[test]
fn test_watching() {
    let (_folder, db) = base::db();
    let (_root, mut settings) = base::settings_fixture();
    settings.providers = Default::default();
    settings.agents = Default::default();
    let mut once = Vec::new();
    office::watch(
        &db,
        &settings,
        &mut once,
        &WatchOptions {
            width: 80,
            terminal: false,
            colors: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(String::from_utf8_lossy(&once).contains("The office is closed"));

    let mut frames: Vec<f64> = Vec::new();
    let mut live: Vec<u8> = Vec::new();
    let result = office::watch_with_sleep(
        &db,
        &settings,
        &mut live,
        &WatchOptions {
            width: 80,
            height: 10,
            terminal: true,
            colors: false,
            ..Default::default()
        },
        &mut |seconds| {
            frames.push(seconds);
            if frames.len() == 3 {
                Err(WatchError::Interrupted)
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(result, Err(WatchError::Interrupted)));
    let text = String::from_utf8_lossy(&live);
    assert_eq!(text.matches("The office is closed").count(), 3);
    assert!(text.contains("\x1b[?25h"));
    assert!(text.contains("\x1b[?1049l"));
}

#[test]
fn test_watch_refreshes_terminal_size() {
    let (_folder, db) = base::db();
    let (_root, settings) = base::settings_fixture();
    let store = base::store(&db);
    let job = base::job(&store);
    let long_objective = "x".repeat(200);
    db.execute(
        "UPDATE jobs SET objective = ? WHERE id = ?",
        &[&long_objective, &job.id],
    )
    .unwrap();
    let mut live = Vec::new();
    let mut sleeps = 0;
    let mut sizes = [(80usize, 10usize), (60, 6), (40, 5)].into_iter();
    let result = office::watch_with_size(
        &db,
        &settings,
        &mut live,
        &WatchOptions {
            seconds: 1.0,
            width: 80,
            height: 10,
            terminal: true,
            colors: false,
        },
        &mut |_seconds| {
            sleeps += 1;
            if sleeps == 3 {
                Err(WatchError::Interrupted)
            } else {
                Ok(())
            }
        },
        &mut || sizes.next().unwrap_or((40, 5)),
    );
    assert!(matches!(result, Err(WatchError::Interrupted)));
    let raw = String::from_utf8_lossy(&live)
        .replace("\x1b[?25h", "")
        .replace("\x1b[?1049l", "");
    let frames: Vec<&str> = raw.split("\x1b[H\x1b[2J").collect();
    assert_eq!(frames.len(), 3);
    for (index, (width, height)) in [(60usize, 6usize), (40, 5)].into_iter().enumerate() {
        let frame = frames[index + 1];
        let lines: Vec<&str> = frame.split('\n').collect();
        assert!(
            lines.len() <= height,
            "frame {index} has {} lines, expected at most {height}: {frame:?}",
            lines.len()
        );
        for line in lines {
            assert!(
                line.chars().count() <= width,
                "frame {index} line longer than {width}: {line:?}"
            );
        }
    }
}
