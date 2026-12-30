use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use ai_council::models::Usage;
use ai_council::orchestrator::limiter::SpeedLimiter;
use ai_council::security::broker::{
    Answer, Broker, BrokerOptions, Grant, MAX_UPSTREAM_FAILURES,
};
use bytes::Bytes;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const KEY: &str = "sk-very-secret";

fn body() -> Value {
    json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]})
}

fn ok() -> Value {
    json!({
        "choices": [{"message": {"content": "yo"}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5}
    })
}

fn merge(mut base: Value, extra: Value) -> Value {
    for (key, value) in extra.as_object().expect("extra object") {
        base[key] = value.clone();
    }
    base
}

struct SeenRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl SeenRequest {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request JSON")
    }
}

enum Plan {
    Response {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Stream {
        headers: Vec<(String, String)>,
        chunks: Vec<(f64, Vec<u8>)>,
    },
    Partial {
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Close,
    Hang {
        started: Rc<Notify>,
        cancel: CancellationToken,
    },
}

impl Plan {
    fn json(status: u16, value: Value) -> Plan {
        Plan::Response {
            status,
            headers: vec![(
                "content-type".to_string(),
                "application/json".to_string(),
            )],
            body: serde_json::to_vec(&value).expect("JSON body"),
        }
    }

    fn status(status: u16) -> Plan {
        Plan::Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn text(status: u16, text: impl Into<String>) -> Plan {
        Plan::Response {
            status,
            headers: vec![(
                "content-type".to_string(),
                "text/plain".to_string(),
            )],
            body: text.into().into_bytes(),
        }
    }

    fn headers(status: u16, headers: &[(&str, &str)]) -> Plan {
        Plan::Response {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: Vec::new(),
        }
    }
}

type AnswerFn = dyn Fn(&SeenRequest) -> Plan;
type SharedAnswer = Rc<RefCell<Box<AnswerFn>>>;

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<SeenRequest> {
    let mut buffer = Vec::new();
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        let mut temp = [0u8; 4096];
        let read = stream.read(&mut temp).await?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "client closed",
            ));
        }
        buffer.extend_from_slice(&temp[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buffer.len() < body_start + length {
        let mut temp = [0u8; 4096];
        let read = stream.read(&mut temp).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&temp[..read]);
    }
    let end = (body_start + length).min(buffer.len());
    let body = buffer[body_start..end].to_vec();
    Ok(SeenRequest {
        method,
        target,
        headers,
        body,
    })
}

async fn handle_upstream(
    mut stream: TcpStream,
    seen: Rc<RefCell<Vec<SeenRequest>>>,
    answer: SharedAnswer,
) -> std::io::Result<()> {
    let request = read_request(&mut stream).await?;
    let plan = {
        let answer = answer.borrow();
        answer(&request)
    };
    seen.borrow_mut().push(request);
    match plan {
        Plan::Response {
            status,
            headers,
            body,
        } => {
            let mut head = format!("HTTP/1.1 {status} X\r\n");
            let mut has_length = false;
            for (name, value) in &headers {
                if name.eq_ignore_ascii_case("content-length") {
                    has_length = true;
                }
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            if !has_length {
                head.push_str(&format!("content-length: {}\r\n", body.len()));
            }
            head.push_str("connection: close\r\n\r\n");
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(&body).await?;
            stream.flush().await?;
        }
        Plan::Stream { headers, chunks } => {
            let mut head = "HTTP/1.1 200 OK\r\n".to_string();
            for (name, value) in &headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("connection: close\r\n\r\n");
            stream.write_all(head.as_bytes()).await?;
            stream.flush().await?;
            for (delay, chunk) in chunks {
                if delay > 0.0 {
                    tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                }
                stream.write_all(&chunk).await?;
                stream.flush().await?;
            }
        }
        Plan::Partial { headers, body } => {
            let mut head = "HTTP/1.1 200 OK\r\n".to_string();
            for (name, value) in &headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("connection: close\r\n\r\n");
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(&body).await?;
            stream.flush().await?;
        }
        Plan::Close => {}
        Plan::Hang { started, cancel } => {
            started.notify_one();
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            }
        }
    }
    Ok(())
}

async fn serve_upstream(
    listener: TcpListener,
    seen: Rc<RefCell<Vec<SeenRequest>>>,
    answer: SharedAnswer,
    cancel: CancellationToken,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            result = listener.accept() => result,
        };
        let Ok((stream, _)) = accepted else {
            break;
        };
        let _ = stream.set_nodelay(true);
        let seen = seen.clone();
        let answer = answer.clone();
        tokio::task::spawn_local(async move {
            let _ = handle_upstream(stream, seen, answer).await;
        });
    }
}

struct Reply {
    status: u16,
    headers: String,
    body: Bytes,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("reply JSON")
    }
}

struct Office {
    seen: Rc<RefCell<Vec<SeenRequest>>>,
    answer: SharedAnswer,
    limiter: Rc<SpeedLimiter>,
    answers: Rc<RefCell<Vec<Answer>>>,
    broker: Broker,
    grant: Rc<RefCell<Grant>>,
    blocked: Rc<RefCell<Option<String>>>,
    socket: PathBuf,
    upstream_cancel: CancellationToken,
}

impl Office {
    async fn new(dir: &Path) -> Office {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let address = listener.local_addr().expect("upstream address");
        let seen = Rc::new(RefCell::new(Vec::new()));
        let answer: SharedAnswer = Rc::new(RefCell::new(Box::new(|_| {
            Plan::json(200, ok())
        })));
        let upstream_cancel = CancellationToken::new();
        tokio::task::spawn_local(serve_upstream(
            listener,
            seen.clone(),
            answer.clone(),
            upstream_cancel.clone(),
        ));
        let limiter = Rc::new(SpeedLimiter::new(2));
        let blocked: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let answers: Rc<RefCell<Vec<Answer>>> = Rc::new(RefCell::new(Vec::new()));
        let grant = Rc::new(RefCell::new(Grant::new(
            "t",
            "a",
            50.0,
            1000.0,
            HashSet::from(["m".to_string()]),
        )));
        let broker = {
            let blocked = blocked.clone();
            let answers = answers.clone();
            Broker::new(
                &format!("http://{address}/v1/"),
                KEY,
                limiter.clone(),
                BrokerOptions {
                    gate: Rc::new(move |_| blocked.borrow().clone()),
                    on_answer: Rc::new(move |_, answer| {
                        answers.borrow_mut().push(answer.clone())
                    }),
                    ..Default::default()
                },
            )
        };
        let socket = dir.join("s");
        broker
            .open(grant.clone(), &socket)
            .await
            .expect("open broker socket");
        let mode = std::fs::metadata(&socket)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        Office {
            seen,
            answer,
            limiter,
            answers,
            broker,
            grant,
            blocked,
            socket,
            upstream_cancel,
        }
    }

    fn set_answer(&self, answer: impl Fn(&SeenRequest) -> Plan + 'static) {
        *self.answer.borrow_mut() = Box::new(answer);
    }

    async fn ask_result(
        &self,
        body: Value,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Result<Reply, reqwest::Error> {
        let client = reqwest::Client::builder()
            .unix_socket(self.socket.as_path())
            .timeout(Duration::from_secs(5))
            .build()
            .expect("build client");
        let method =
            reqwest::Method::from_bytes(method.as_bytes()).expect("HTTP method");
        let url = format!("http://broker{path}");
        let mut request = client.request(method, url).json(&body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await?;
        let status = response.status().as_u16();
        let headers = format!("{:?}", response.headers());
        let body = response.bytes().await?;
        Ok(Reply {
            status,
            headers,
            body,
        })
    }

    async fn ask(&self, body: Value) -> Reply {
        self.ask_result(body, "POST", "/v1/chat/completions", &[])
            .await
            .expect("ask")
    }

    async fn ask_with(
        &self,
        body: Value,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Reply {
        self.ask_result(body, method, path, headers)
            .await
            .expect("ask")
    }

    async fn shutdown(&self) {
        self.broker.aclose().await;
        self.upstream_cancel.cancel();
    }
}

macro_rules! office_test {
    ($name:ident, |$office:ident| $body:block) => {
        #[tokio::test]
        async fn $name() {
            let local = tokio::task::LocalSet::new();
            local
                .run_until(async {
                    let dir = tempfile::tempdir().expect("tempdir");
                    let $office = Rc::new(Office::new(dir.path()).await);
                    $body
                    $office.shutdown().await;
                })
                .await;
        }
    };
}

office_test!(test_measures_complete_answers, |office| {
    office.set_answer(|_| Plan::Stream {
        headers: Vec::new(),
        chunks: vec![
            (
                0.0,
                b"data: {\"choices\": [{\"delta\": {\"content\": \"a\"}}]}\n\n"
                    .to_vec(),
            ),
            (
                0.2,
                b"data: {\"choices\": [], \"usage\": {\"prompt_tokens\": 9, \"completion_tokens\": 40}}\n\ndata: [DONE]\n\n"
                    .to_vec(),
            ),
        ],
    });
    office
        .ask(merge(body(), json!({"stream": true})))
        .await;
    office.set_answer(|_| Plan::json(200, ok()));
    office.ask(body()).await;
    office.set_answer(|_| Plan::status(503));
    office.ask(body()).await;
    let answers = office.answers.borrow();
    assert_eq!(answers.len(), 2);
    let first = &answers[0];
    let second = &answers[1];
    let speed = first.speed.expect("speed of the streamed answer");
    assert!(
        speed > 100.0 && speed < 210.0,
        "speed was {speed}"
    );
    assert_eq!(
        (first.usage.output_tokens, first.in_flight),
        (40, 1)
    );
    assert_eq!(second.speed, None);
});

office_test!(test_adds_the_key_and_counts_usage, |office| {
    let reply = office
        .ask_with(
            body(),
            "POST",
            "/v1/chat/completions",
            &[("Authorization", "Bearer mine"), ("X-Extra", "1")],
        )
        .await;
    assert_eq!(reply.json(), ok());
    {
        let seen = office.seen.borrow();
        let sent = &seen[0];
        assert_eq!(sent.method, "POST");
        assert_eq!(sent.target, "/v1/chat/completions");
        assert_eq!(
            sent.headers.get("authorization"),
            Some(&format!("Bearer {KEY}"))
        );
        assert!(!sent.headers.contains_key("x-extra"));
    }
    let combined = format!("{}{}", reply.text(), reply.headers);
    assert!(!combined.contains(KEY));
    assert_eq!(
        office.grant.borrow().usage,
        Usage {
            requests: 1,
            input_tokens: 10,
            output_tokens: 5,
        }
    );
});

office_test!(test_streams_and_reads_the_reported_usage, |office| {
    let chunks = vec![
        b"data: {\"choices\":[]}\n\nda".to_vec(),
        b"ta: {\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3}}\n\n"
            .to_vec(),
    ];
    let expected: Vec<u8> = chunks.concat();
    let answer_chunks = chunks.clone();
    office.set_answer(move |_| Plan::Stream {
        headers: vec![(
            "content-type".to_string(),
            "text/event-stream".to_string(),
        )],
        chunks: answer_chunks
            .iter()
            .cloned()
            .map(|chunk| (0.0, chunk))
            .collect(),
    });
    let reply = office
        .ask(merge(body(), json!({"stream": true})))
        .await;
    assert_eq!(reply.body.as_ref(), expected.as_slice());
    let sent = &office.seen.borrow()[0];
    let sent_json = sent.json();
    assert_eq!(
        sent_json["stream_options"],
        json!({"include_usage": true})
    );
    assert_eq!(
        office.grant.borrow().usage,
        Usage {
            requests: 1,
            input_tokens: 7,
            output_tokens: 3,
        }
    );
});

office_test!(test_refuses_everything_else, |office| {
    let cases = vec![
        (merge(body(), json!({"model": "expensive"})), "POST", "/v1/chat/completions"),
        (merge(body(), json!({"messages": "x"})), "POST", "/v1/chat/completions"),
        (
            merge(
                body(),
                json!({"messages": [{"role": "user", "content": [{"image_url": {"url": "http://evil/x"}}]}]}),
            ),
            "POST",
            "/v1/chat/completions",
        ),
        (body(), "POST", "/v1/files"),
        (body(), "POST", "/v1/chat/completions?x=1"),
        (body(), "DELETE", "/v1/chat/completions"),
    ];
    for (request, method, path) in cases {
        let reply = office.ask_with(request, method, path, &[]).await;
        assert!(
            (400..=428).contains(&reply.status),
            "unexpected status {} for {method} {path}",
            reply.status
        );
    }
    assert!(office.seen.borrow().is_empty());
});

office_test!(test_unknown_fields_are_dropped_and_output_is_capped, |office| {
    office
        .ask(merge(
            body(),
            json!({
                "max_tokens": 1_000_000_000_i64,
                "user": "me",
                "webhook": "http://evil"
            }),
        ))
        .await;
    let sent = office.seen.borrow()[0].json();
    let max_output = office.grant.borrow().max_output;
    assert_eq!(
        sent,
        merge(body(), json!({"max_tokens": max_output}))
    );
});

office_test!(
    test_budget_and_gate_end_the_work_without_a_retryable_error,
    |office| {
        office.grant.borrow_mut().max_tokens = 15.0;
        assert_eq!(office.ask(body()).await.status, 200);
        let reply = office.ask(body()).await;
        assert_eq!(
            (
                reply.status,
                office.grant.borrow().exhausted,
                office.seen.borrow().len(),
            ),
            (403, true, 1)
        );
        office.grant.borrow_mut().max_tokens = 1000.0;
        *office.blocked.borrow_mut() = Some("stopped".to_string());
        let reply = office.ask(body()).await;
        assert_eq!(
            (reply.status, office.seen.borrow().len()),
            (403, 1)
        );
        assert!(reply.text().contains("stopped"));
    }
);

office_test!(
    test_congestion_slows_down_and_gives_up_after_a_while,
    |office| {
        office.set_answer(|_| Plan::status(503));
        let mut codes = Vec::new();
        for _ in 0..=MAX_UPSTREAM_FAILURES {
            codes.push(office.ask(body()).await.status);
        }
        let mut expected = vec![503u16; MAX_UPSTREAM_FAILURES as usize];
        expected.push(403);
        assert_eq!(codes, expected);
        assert!(office.grant.borrow().last_failure.contains("503"));
        assert_eq!(office.grant.borrow().usage.total(), 0);
    }
);

office_test!(test_retry_after_is_kept, |office| {
    office.set_answer(|_| Plan::headers(429, &[("retry-after", "120")]));
    let reply = office.ask(body()).await;
    assert_eq!(reply.status, 429);
    assert!(office.grant.borrow().retry_at.is_some());
});

office_test!(test_connection_errors_do_not_leak_details, |office| {
    office.set_answer(|_| Plan::Close);
    let reply = office.ask(body()).await;
    assert_eq!(reply.status, 503);
    assert!(!reply.text().contains(KEY));
});

office_test!(test_redirects_are_not_followed, |office| {
    office.set_answer(|_| {
        Plan::headers(307, &[("location", "https://evil.example/")])
    });
    let reply = office.ask(body()).await;
    assert_eq!(reply.status, 503);
    assert_eq!(office.seen.borrow().len(), 1);
});

office_test!(test_rejected_key_is_not_retried, |office| {
    office.set_answer(|_| Plan::text(401, format!("bad key {KEY}")));
    let reply = office.ask(body()).await;
    assert_eq!(reply.status, 403);
    assert!(!reply.text().contains(KEY));
});

office_test!(test_upstream_errors_never_quote_the_key, |office| {
    // The padding puts the key across the places where the text is cut.
    for (status, padding) in [(400, 0), (400, 1990), (429, 0), (503, 0), (503, 495)] {
        office.set_answer(move |_| {
            Plan::text(status, format!("{}{KEY} is wrong", "x".repeat(padding)))
        });
        let reply = office.ask(body()).await;
        assert_eq!(reply.status, status);
        let combined = format!("{}{}", reply.text(), reply.headers);
        assert!(
            !combined.contains("sk-very"),
            "the key leaked with status {status} and padding {padding}"
        );
        assert!(!office.grant.borrow().last_failure.contains(KEY));
    }
});

office_test!(test_broken_upstream_stream_is_not_a_complete_answer, |office| {
    let cases = vec![
        (
            vec![(
                "transfer-encoding".to_string(),
                "chunked".to_string(),
            )],
            b"5\r\nhello\r\n".to_vec(),
        ),
        (
            vec![(
                "content-length".to_string(),
                "1000".to_string(),
            )],
            b"partial".to_vec(),
        ),
    ];
    for (headers, piece) in cases {
        let headers = headers.clone();
        office.set_answer(move |_| Plan::Partial {
            headers: headers.clone(),
            body: piece.clone(),
        });
        let reply = office
            .ask_result(
                merge(body(), json!({"stream": true})),
                "POST",
                "/v1/chat/completions",
                &[],
            )
            .await;
        assert!(reply.is_err(), "a broken stream must not look complete");
        assert_eq!(office.grant.borrow().failures, 1);
        assert!(office.answers.borrow().is_empty());
        office.grant.borrow_mut().failures = 0;
    }
});

office_test!(test_client_that_hangs_up_frees_its_slot, |office| {
    let started = Rc::new(Notify::new());
    let answer_started = started.clone();
    let cancel = office.upstream_cancel.clone();
    office.set_answer(move |_| Plan::Hang {
        started: answer_started.clone(),
        cancel: cancel.clone(),
    });
    let asking = {
        let office = office.clone();
        tokio::task::spawn_local(async move {
            let _ = office
                .ask_result(body(), "POST", "/v1/chat/completions", &[])
                .await;
        })
    };
    started.notified().await;
    asking.abort();
    let _ = asking.await;
    for _ in 0..50 {
        if office.limiter.in_flight() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(office.limiter.in_flight(), 0);
});

office_test!(test_closed_attempts_lose_access, |office| {
    office.broker.close("a").await;
    assert!(
        office
            .ask_result(body(), "POST", "/v1/chat/completions", &[])
            .await
            .is_err()
    );
});
