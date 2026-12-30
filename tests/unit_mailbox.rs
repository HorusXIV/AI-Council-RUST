mod common;

use std::collections::HashMap;
use std::rc::Rc;

use ai_council::db::Database;
use ai_council::mailbox::mailbox::{
    CircularWait, Decisions, Mailbox, MailboxError, MessageRefused, SendOptions, HUMAN, MAX_BODY,
    MAX_REF, MAX_REFS, ORCHESTRATOR,
};
use ai_council::models::{
    DataPolicy, Evidence, JobState, Message, MessageType, TaskState as S,
};
use ai_council::orchestrator::store::{TaskFields, TaskStore};
use ai_council::security::policy::Reach;
use common::base;
use serde_json::{json, Value};

const Q: MessageType = MessageType::Question;
const A: MessageType = MessageType::Answer;
const F: MessageType = MessageType::Finding;

fn mailbox_for(db: &Rc<Database>) -> Mailbox {
    let agents = base::agents();
    let providers: HashMap<String, String> = agents
        .values()
        .map(|agent| (agent.id.clone(), agent.provider.clone()))
        .collect();
    Mailbox::new(
        Rc::clone(db),
        TaskStore::new(Rc::clone(db)),
        agents,
        move |agent_id| {
            let provider = providers
                .get(agent_id)
                .unwrap_or_else(|| panic!("unknown agent {agent_id}"));
            base::reach(provider)
        },
    )
}

fn options(task: &str, sender: &str, recipient: &str, r#type: MessageType) -> SendOptions {
    SendOptions {
        task_id: task.to_string(),
        sender: sender.to_string(),
        recipient: recipient.to_string(),
        r#type,
        body: "hello".to_string(),
        ..SendOptions::default()
    }
}

fn send(boxed: &Mailbox, options: SendOptions) -> Message {
    boxed.send(options).expect("send message")
}

fn refused_text(error: MailboxError) -> String {
    match error {
        MailboxError::MessageRefused(MessageRefused(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn circular_text(error: MailboxError) -> String {
    match error {
        MailboxError::CircularWait(CircularWait(message)) => message,
        other => panic!("expected a circular wait, got {other:?}"),
    }
}

fn assert_refused(result: Result<Message, MailboxError>) -> String {
    match result {
        Err(error) => refused_text(error),
        Ok(message) => panic!("expected a refusal, got message {}", message.id),
    }
}

fn run(store: &TaskStore, task: &str, agent: &str) {
    assert!(
        store
            .claim(task, agent, "fhnw", "me", 60.0)
            .unwrap()
            .is_some()
    );
}

fn job(store: &TaskStore) -> ai_council::models::Job {
    base::job(store)
}

fn add_one(store: &TaskStore, job: &ai_council::models::Job) -> String {
    base::add(store, job, &["a"], &[]).unwrap()["a"].clone()
}

// -- sending --------------------------------------------------------------------------------------------------

#[test]
fn test_message_round_trip() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let mut send_options = options(&t, "ada", "ben", Q);
    send_options.refs = vec!["src/x.py:10".to_string()];
    send_options.evidence = Evidence::Observed;
    send_options.urgent = true;
    let sent = send(&boxed, send_options);
    assert_eq!(boxed.inbox("ben", None, true, false).unwrap(), vec![sent.clone()]);
    assert_eq!(sent.thread_id, sent.id);
    assert_eq!(
        (
            sent.job_id.as_str(),
            sent.task_id.as_str(),
            sent.sender.as_str(),
            sent.read_at
        ),
        (job.id.as_str(), t.as_str(), "ada", None)
    );
    assert_eq!(
        boxed.inbox("ada", None, true, false).unwrap(),
        Vec::<Message>::new()
    );
}

#[test]
fn test_event_names_the_message_but_not_its_text() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let mut send_options = options(&t, "ada", "ben", Q);
    send_options.body = "private words".to_string();
    let message = send(&boxed, send_options);
    let row = db
        .one("SELECT * FROM events WHERE kind = 'message.sent'", &[])
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            row.get::<String>("job_id"),
            row.get::<String>("task_id"),
            row.get::<String>("agent_id")
        ),
        (job.id.clone(), message.task_id.clone(), "ada".to_string())
    );
    let data: Value = serde_json::from_str(&row.get::<String>("data")).unwrap();
    assert_eq!(
        data,
        json!({"id": message.id, "recipient": "ben", "type": "question"})
    );
}

#[test]
fn test_refuses_malformed_messages() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let base_options = || {
        let mut value = options(&t, "ada", "ben", Q);
        value.body = "hi".to_string();
        value
    };
    let mut cases = Vec::new();
    {
        let mut value = base_options();
        value.body = "  \n".to_string();
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.body = "x".repeat(MAX_BODY + 1);
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.refs = vec!["r".to_string(); MAX_REFS + 1];
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.refs = vec!["r".repeat(MAX_REF + 1)];
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.evidence = Evidence::Observed;
        cases.push(value);
    }
    for bad in cases {
        let error = boxed.send(bad).unwrap_err();
        assert!(
            matches!(error, MailboxError::MessageRefused(_)),
            "expected refusal, got {error:?}"
        );
    }
    let mut cases = Vec::new();
    {
        let mut value = base_options();
        value.recipient = "nobody".to_string();
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.recipient = "ada".to_string();
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.recipient = "role:chief_cook".to_string();
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.recipient = "role:ocr_specialist".to_string();
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.sender = "nobody".to_string();
        cases.push(value);
    }
    {
        let mut value = base_options();
        value.reply_to = Some("m-missing".to_string());
        cases.push(value);
    }
    for bad in cases {
        let error = boxed.send(bad).unwrap_err();
        assert!(
            matches!(error, MailboxError::MessageRefused(_)),
            "expected refusal, got {error:?}"
        );
    }
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM messages", &[])
            .unwrap(),
        Some(0)
    );
}

#[test]
fn test_dedupe_key_returns_the_first_message() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let mut first_options = options(&t, "ada", "ben", Q);
    first_options.dedupe_key = Some("k".to_string());
    let first = send(&boxed, first_options);
    let mut second_options = options(&t, "ada", "ben", Q);
    second_options.body = "again".to_string();
    second_options.dedupe_key = Some("k".to_string());
    let second = send(&boxed, second_options);
    assert_eq!(second, first);
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM messages", &[])
            .unwrap(),
        Some(1)
    );
}

#[test]
fn test_role_address_prefers_a_free_colleague() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    let sent = send(
        &boxed,
        options(&ids["a"], "grace", "role:junior_developer", Q),
    );
    assert_eq!(sent.recipient, "ada");
    run(&store, &ids["b"], "ada");
    let sent = send(
        &boxed,
        options(&ids["a"], "grace", "role:junior_developer", Q),
    );
    assert_eq!(sent.recipient, "ben");
    let sent = send(
        &boxed,
        options(&ids["a"], "ben", "role:junior_developer", Q),
    );
    assert_eq!(sent.recipient, "ada");
}

#[test]
fn test_reply_joins_task_and_thread_of_the_question() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    let question = send(&boxed, options(&ids["a"], "ada", "ben", Q));
    let mut reply_options = options(&ids["b"], "ben", "ada", A);
    reply_options.reply_to = Some(question.id.clone());
    let reply = send(&boxed, reply_options);
    assert_eq!(
        (
            reply.task_id.as_str(),
            reply.thread_id.as_str(),
            reply.reply_to.as_deref()
        ),
        (ids["a"].as_str(), question.id.as_str(), Some(question.id.as_str()))
    );
}

#[test]
fn test_reply_needs_a_message_the_sender_took_part_in() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let question = send(&boxed, options(&add_one(&store, &job), "ada", "ben", Q));
    let mut wrong_sender = options(&question.task_id, "grace", "ada", A);
    wrong_sender.reply_to = Some(question.id.clone());
    let error = boxed.send(wrong_sender).unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
    let other_job = base::job(&store);
    let other_task = add_one(&store, &other_job);
    let mut wrong_job = options(&other_task, "ben", "ada", A);
    wrong_job.reply_to = Some(question.id.clone());
    let error = boxed.send(wrong_job).unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
}

// -- budgets --------------------------------------------------------------------------------------------------

#[test]
fn test_junior_and_premium_budgets_are_separate() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"budget": {"junior_messages": 2, "premium_messages": 1}}))],
    )
    .unwrap()["a"]
        .clone();
    send(&boxed, options(&t, "ada", "ben", Q));
    send(&boxed, options(&t, "ada", "grace", F));
    let message = assert_refused(boxed.send(options(&t, "ada", "ben", Q)));
    assert!(message.contains("budget"));
    send(&boxed, options(&t, "ada", "claude", Q));
    let message = assert_refused(boxed.send(options(&t, "ada", "codex", Q)));
    assert!(message.contains("budget"));
}

#[test]
fn test_budget_is_per_task() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(
        &store,
        &job,
        &[],
        &[
            ("a", json!({"budget": {"junior_messages": 1}})),
            ("b", json!({"budget": {"junior_messages": 1}})),
        ],
    )
    .unwrap();
    send(&boxed, options(&ids["a"], "ada", "ben", Q));
    send(&boxed, options(&ids["b"], "ada", "ben", Q));
}

#[test]
fn test_first_answer_is_free_but_only_the_first() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"budget": {"junior_messages": 2}}))],
    )
    .unwrap()["a"]
        .clone();
    let question = send(&boxed, options(&t, "ada", "ben", Q));
    let mut first_answer = options(&t, "ben", "ada", A);
    first_answer.reply_to = Some(question.id.clone());
    send(&boxed, first_answer);
    let mut second_answer = options(&t, "ben", "ada", A);
    second_answer.reply_to = Some(question.id.clone());
    send(&boxed, second_answer);
    let mut third_answer = options(&t, "ben", "ada", A);
    third_answer.reply_to = Some(question.id.clone());
    let message = assert_refused(boxed.send(third_answer));
    assert!(message.contains("budget"));
}

#[test]
fn test_answers_to_answers_are_not_a_free_conversation() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"budget": {"junior_messages": 3}}))],
    )
    .unwrap()["a"]
        .clone();
    let mut last = send(&boxed, options(&t, "ada", "ben", Q));
    let mut names = ["ada", "ben"];
    let mut refused = false;
    for _ in 0..10 {
        names.reverse();
        let mut answer_options = options(&t, names[0], names[1], A);
        answer_options.reply_to = Some(last.id.clone());
        match boxed.send(answer_options) {
            Ok(message) => last = message,
            Err(error) => {
                assert!(refused_text(error).contains("budget"));
                refused = true;
                break;
            }
        }
    }
    assert!(refused);
}

#[test]
fn test_only_the_person_asked_answers_for_free() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"budget": {"junior_messages": 1}}))],
    )
    .unwrap()["a"]
        .clone();
    let question = send(&boxed, options(&t, "ada", "ben", Q));
    for (sender, recipient) in [("ada", "ben"), ("ben", "grace")] {
        let mut answer_options = options(&t, sender, recipient, A);
        answer_options.reply_to = Some(question.id.clone());
        let message = assert_refused(boxed.send(answer_options));
        assert!(message.contains("budget"));
    }
    let mut free_answer = options(&t, "ben", "ada", A);
    free_answer.reply_to = Some(question.id.clone());
    send(&boxed, free_answer);
}

#[test]
fn test_question_read_but_not_answered_is_opened_again() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let question = send(&boxed, options(&t, "ada", "ben", Q));
    let other = send(&boxed, options(&t, "grace", "ben", Q));
    boxed
        .wait_for_answer(&t, "ada", &question.id, 60.0)
        .unwrap();
    boxed
        .mark_read("ben", [question.id.clone(), other.id.clone()])
        .unwrap();
    boxed.reopen_unanswered("ben").unwrap();
    assert_eq!(
        boxed
            .inbox("ben", None, true, false)
            .unwrap()
            .iter()
            .map(|message| message.id.clone())
            .collect::<Vec<_>>(),
        vec![question.id.clone()]
    );
    let mut answer_options = options(&t, "ben", "ada", A);
    answer_options.reply_to = Some(question.id.clone());
    send(&boxed, answer_options);
    assert!(boxed.answered("ben", &question.id).unwrap());
    boxed.mark_read("ben", [question.id.clone()]).unwrap();
    boxed.reopen_unanswered("ben").unwrap();
    assert!(boxed.inbox("ben", None, true, false).unwrap().is_empty());
}

#[test]
fn test_person_and_orchestrator_are_not_limited() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"budget": {"junior_messages": 0, "premium_messages": 0}}))],
    )
    .unwrap()["a"]
        .clone();
    send(&boxed, options(&t, HUMAN, "ada", Q));
    send(&boxed, options(&t, "ada", HUMAN, Q));
    send(&boxed, options(&t, ORCHESTRATOR, "claude", Q));
}

// -- data policy ----------------------------------------------------------------------------------------------

#[test]
fn test_unclear_or_local_data_never_reaches_an_external_agent() {
    for policy in [DataPolicy::LocalOnly, DataPolicy::Unset] {
        let (_folder, db) = base::db();
        let store = base::store(&db);
        let boxed = mailbox_for(&db);
        let job = base::make_job(&store, policy, true, "/src/repo");
        let t = add_one(&store, &job);
        send(&boxed, options(&t, "ada", "ben", Q));
        let message = assert_refused(boxed.send(options(&t, "ada", "claude", Q)));
        assert!(message.contains("policy"));
    }
}

#[test]
fn test_message_can_be_stricter_than_its_task() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let mut stricter = options(&t, "ada", "claude", Q);
    stricter.data_policy = DataPolicy::LocalOnly;
    let error = boxed.send(stricter).unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
    let mut local = options(&t, "ada", "ben", Q);
    local.data_policy = DataPolicy::LocalOnly;
    let sent = send(&boxed, local);
    assert_eq!(sent.data_policy, DataPolicy::LocalOnly);
}

#[test]
fn test_replies_inherit_the_policy_of_the_question() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let mut question_options = options(&t, "ada", "ben", Q);
    question_options.data_policy = DataPolicy::LocalOnly;
    let question = send(&boxed, question_options);
    let mut reply_options = options(&t, "ben", "ada", A);
    reply_options.reply_to = Some(question.id.clone());
    reply_options.data_policy = DataPolicy::ExternalAllowed;
    let reply = send(&boxed, reply_options);
    assert_eq!(reply.data_policy, DataPolicy::LocalOnly);
}

#[test]
fn test_ineligible_job_does_not_reach_fhnw() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = base::make_job(&store, DataPolicy::ExternalAllowed, false, "/src/repo");
    let t = add_one(&store, &job);
    let error = boxed.send(options(&t, "claude", "ben", Q)).unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
}

// -- reading --------------------------------------------------------------------------------------------------

#[test]
fn test_reading_and_acknowledging() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    let first = send(&boxed, options(&ids["a"], "ada", "ben", Q));
    let second = send(&boxed, options(&ids["b"], "ada", "ben", Q));
    assert_eq!(
        boxed
            .inbox("ben", Some(&ids["b"]), true, true)
            .unwrap()
            .iter()
            .map(|message| message.id.clone())
            .collect::<Vec<_>>(),
        vec![second.id.clone()]
    );
    assert_eq!(
        boxed
            .inbox("ben", None, true, false)
            .unwrap()
            .iter()
            .map(|message| message.id.clone())
            .collect::<Vec<_>>(),
        vec![first.id.clone()]
    );
    assert_eq!(
        boxed
            .inbox("ben", None, false, false)
            .unwrap()
            .iter()
            .map(|message| message.id.clone())
            .collect::<Vec<_>>(),
        vec![first.id.clone(), second.id.clone()]
    );
    boxed.ack("ben", &first.id).unwrap();
    let row = db
        .one(
            "SELECT * FROM messages WHERE id = ?",
            &[&first.id],
        )
        .unwrap()
        .unwrap();
    let read_at: Option<f64> = row.get("read_at");
    let acked_at: Option<f64> = row.get("acked_at");
    assert!(read_at.is_some() && acked_at.is_some());
    boxed.ack("ben", &first.id).unwrap();
    assert_eq!(
        db.value::<Option<f64>>(
            "SELECT acked_at FROM messages WHERE id = ?",
            &[&first.id]
        )
        .unwrap()
        .flatten(),
        acked_at
    );
    let error = boxed.ack("grace", &second.id).unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
}

#[test]
fn test_thread_returns_the_latest_messages_in_order() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let mut sent = Vec::new();
    for index in 0..5 {
        let mut message_options = options(&t, "ada", "ben", F);
        message_options.body = index.to_string();
        sent.push(send(&boxed, message_options).id);
    }
    assert_eq!(
        boxed
            .thread(&t, 3)
            .unwrap()
            .iter()
            .map(|message| message.id.clone())
            .collect::<Vec<_>>(),
        sent[2..].to_vec()
    );
}

// -- waiting --------------------------------------------------------------------------------------------------

#[test]
fn test_wait_ends_with_the_answer() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    run(&store, &t, "ada");
    let question = send(&boxed, options(&t, "ada", "ben", Q));
    boxed
        .wait_for_answer(&t, "ada", &question.id, 60.0)
        .unwrap();
    store
        .transition(&t, S::WaitingMessage, "", TaskFields::default())
        .unwrap();
    assert!(store.advance().unwrap().is_empty());
    let mut answer_options = options(&t, "ben", "ada", A);
    answer_options.reply_to = Some(question.id.clone());
    send(&boxed, answer_options);
    assert_eq!(store.advance().unwrap(), vec![t.clone()]);
    assert_eq!(store.get(&t).unwrap().state, S::Ready);
}

#[test]
fn test_wait_ends_after_its_time() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    run(&store, &t, "ada");
    let question = send(&boxed, options(&t, "ada", "ben", Q));
    boxed
        .wait_for_answer(&t, "ada", &question.id, 0.0)
        .unwrap();
    store
        .transition(&t, S::WaitingMessage, "", TaskFields::default())
        .unwrap();
    assert_eq!(store.advance().unwrap(), vec![t.clone()]);
    assert!(store.get(&t).unwrap().reason.contains("no answer"));
}

#[test]
fn test_only_own_questions_to_agents_can_be_waited_for() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let not_own = send(&boxed, options(&t, "ben", "ada", Q));
    let error = boxed
        .wait_for_answer(&t, "ada", &not_own.id, 60.0)
        .unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
    let to_person = send(&boxed, options(&t, "ada", HUMAN, Q));
    let error = boxed
        .wait_for_answer(&t, "ada", &to_person.id, 60.0)
        .unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
}

#[test]
fn test_circular_wait_for_answers_is_refused() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(&store, &job, &["a", "b", "c"], &[]).unwrap();
    let first = send(&boxed, options(&ids["a"], "ada", "ben", Q));
    boxed
        .wait_for_answer(&ids["a"], "ada", &first.id, 60.0)
        .unwrap();
    let second = send(&boxed, options(&ids["b"], "ben", "grace", Q));
    boxed
        .wait_for_answer(&ids["b"], "ben", &second.id, 60.0)
        .unwrap();
    let third = send(&boxed, options(&ids["c"], "grace", "ada", Q));
    let error = boxed
        .wait_for_answer(&ids["c"], "grace", &third.id, 60.0)
        .unwrap_err();
    assert!(circular_text(error).contains("answer"));
    assert_eq!(
        db.value::<i64>("SELECT count(*) FROM waits", &[])
            .unwrap(),
        Some(2)
    );
}

#[test]
fn test_new_wait_replaces_the_old_one() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let t = add_one(&store, &job);
    let to_ben = send(&boxed, options(&t, "ada", "ben", Q));
    boxed
        .wait_for_answer(&t, "ada", &to_ben.id, 60.0)
        .unwrap();
    let to_grace = send(&boxed, options(&t, "ada", "grace", Q));
    boxed
        .wait_for_answer(&t, "ada", &to_grace.id, 60.0)
        .unwrap();
    let rows = db.all("SELECT * FROM waits", &[]).unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.get::<String>("on_agent"))
            .collect::<Vec<_>>(),
        vec!["grace".to_string()]
    );
}

#[test]
fn test_circular_wait_for_tasks_is_refused() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(
        &store,
        &job,
        &["a"],
        &[("b", json!(["a"])), ("c", json!(["b"])), ("d", json!([]))],
    )
    .unwrap();
    let error = boxed
        .wait_for_task(&ids["a"], "ada", &ids["c"], 60.0)
        .unwrap_err();
    assert!(matches!(error, MailboxError::CircularWait(_)));
    let error = boxed
        .wait_for_task(&ids["a"], "ada", &ids["a"], 60.0)
        .unwrap_err();
    assert!(matches!(error, MailboxError::CircularWait(_)));
    boxed
        .wait_for_task(&ids["d"], "ben", &ids["a"], 60.0)
        .unwrap();
    let error = boxed
        .wait_for_task(&ids["a"], "ada", &ids["d"], 60.0)
        .unwrap_err();
    assert!(matches!(error, MailboxError::CircularWait(_)));
}

#[test]
fn test_ended_tasks_do_not_close_a_circle() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(&store, &job, &["a"], &[("b", json!(["a"]))]).unwrap();
    store
        .transition(&ids["b"], S::Cancelled, "", TaskFields::default())
        .unwrap();
    boxed
        .wait_for_task(&ids["a"], "ada", &ids["b"], 60.0)
        .unwrap();
}

#[test]
fn test_task_of_another_job_cannot_be_waited_for() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let first_job = job(&store);
    let second_job = base::job(&store);
    let first_task = add_one(&store, &first_job);
    let other_task = add_one(&store, &second_job);
    let error = boxed
        .wait_for_task(&first_task, "ada", &other_task, 60.0)
        .unwrap_err();
    assert!(matches!(error, MailboxError::MessageRefused(_)));
}

// -- turns ----------------------------------------------------------------------------------------------------

#[test]
fn test_pending_turns_group_and_batch() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let job = job(&store);
    let ids = base::add(&store, &job, &["a", "b"], &[]).unwrap();
    let one = send(&boxed, options(&ids["a"], "ada", "claude", Q));
    let two = send(&boxed, options(&ids["b"], "ben", "claude", Q));
    let junior = send(&boxed, options(&ids["a"], "ada", "ben", Q));
    send(&boxed, options(&ids["a"], "ada", "grace", F));
    send(&boxed, options(&ids["a"], "ada", HUMAN, Q));
    let turns = boxed.pending_turns(600.0, 3).unwrap();
    assert_eq!(
        turns
            .iter()
            .map(|turn| {
                (
                    turn.agent_id.as_str(),
                    turn.messages
                        .iter()
                        .map(|message| message.id.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>(),
        vec![
            ("ben", vec![junior.id.as_str()]),
            ("claude", vec![one.id.as_str(), two.id.as_str()]),
        ]
    );
    assert_eq!(turns[0].due_at, junior.created_at);
    assert_eq!(turns[1].due_at, one.created_at + 600.0);
    assert_eq!(
        boxed.pending_turns(600.0, 2).unwrap()[0].due_at,
        one.created_at
    );
    let mut urgent = options(&ids["a"], "ada", "claude", Q);
    urgent.urgent = true;
    send(&boxed, urgent);
    assert_eq!(
        boxed.pending_turns(600.0, 9).unwrap()[0].due_at,
        one.created_at
    );
    assert!(!boxed.inbox("ben", None, true, false).unwrap().is_empty());
}

#[test]
fn test_no_turns_for_read_messages_or_paused_jobs() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let boxed = mailbox_for(&db);
    let first_job = base::job(&store);
    let other_job = base::job(&store);
    let first_task = add_one(&store, &first_job);
    send(&boxed, options(&first_task, "ada", "ben", Q));
    boxed.inbox("ben", None, true, true).unwrap();
    let other_task = add_one(&store, &other_job);
    send(&boxed, options(&other_task, "ada", "ben", Q));
    store
        .set_job_state(&other_job.id, JobState::Paused)
        .unwrap();
    assert!(boxed.pending_turns(0.0, 1).unwrap().is_empty());
}

// -- decisions ------------------------------------------------------------------------------------------------

#[test]
fn test_decisions_log() {
    let (_folder, db) = base::db();
    let store = base::store(&db);
    let log = Decisions::new(Rc::clone(&db), base::store(&db));
    let job = base::job(&store);
    let t = base::add(
        &store,
        &job,
        &[],
        &[("a", json!({"data_policy": "local_only"}))],
    )
    .unwrap()["a"]
        .clone();
    let old = log
        .record(
            &job.id,
            "claude",
            "Use SQLite",
            "simple",
            None,
            DataPolicy::Unset,
            None,
        )
        .unwrap();
    let new = log
        .record(
            &job.id,
            "ada",
            "WAL",
            "b",
            Some(&t),
            DataPolicy::Unset,
            Some(&old.id),
        )
        .unwrap();
    assert_eq!(
        (old.data_policy, new.data_policy),
        (DataPolicy::ExternalAllowed, DataPolicy::LocalOnly)
    );
    assert_eq!(
        log.list(&job.id, Reach::Machine, false).unwrap(),
        vec![old.clone(), new.clone()]
    );
    assert_eq!(
        log.list(&job.id, Reach::Machine, true).unwrap(),
        vec![new.clone()]
    );
    assert_eq!(
        log.list(&job.id, Reach::External, false).unwrap(),
        vec![old.clone()]
    );
    assert_eq!(
        db.value::<i64>(
            "SELECT count(*) FROM events WHERE kind = 'decision.recorded'",
            &[]
        )
        .unwrap(),
        Some(2)
    );
    let other_job = base::job(&store);
    let error = log
        .record(
            &other_job.id,
            "ada",
            "x",
            "y",
            None,
            DataPolicy::Unset,
            Some(&old.id),
        )
        .unwrap_err();
    match error {
        MailboxError::Invalid(message) => {
            assert!(message.contains("there is no decision"));
        }
        other => panic!("expected an invalid decision, got {other:?}"),
    }
}
