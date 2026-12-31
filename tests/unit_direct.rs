use std::cell::RefCell;
use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai_council::direct::{AskOptions, Direct, DirectError, DirectOptions, Sleep};
use base64::Engine as _;
use ai_council::documents::ocr::{Ocr, What};
use bytes::Bytes;
use futures_util::{Stream, stream};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const KEY: &str = "sk-very-secret-key";

type Body = http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>;

fn full(data: impl Into<Bytes>) -> Body {
    Full::new(data.into())
        .map_err(|never: Infallible| -> std::io::Error { match never {} })
        .boxed_unsync()
}

fn said(text: Option<&str>, reason: &str) -> Outcome {
    let body = json!({
        "choices": [{"message": {"content": text}, "finish_reason": reason}],
    });
    Outcome::Json {
        status: 200,
        body: body.to_string(),
    }
}

fn pieces(deltas: Vec<Value>, reason: Option<&'static str>, breaks: bool) -> Outcome {
    Outcome::Pieces {
        deltas,
        reason,
        breaks,
    }
}

#[derive(Clone)]
enum Outcome {
    Json { status: u16, body: String },
    Pieces {
        deltas: Vec<Value>,
        reason: Option<&'static str>,
        breaks: bool,
    },
    Forever,
    Fail,
    Delay { millis: u64, text: String },
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Value,
}

struct State {
    answers: VecDeque<Outcome>,
    seen: Vec<Seen>,
    now: usize,
    most: usize,
}

fn json_response(status: u16, body: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(full(body.to_string()))
        .unwrap()
}

fn sse_response<S>(stream: S) -> Response<Body>
where
    S: Stream<Item = Result<Frame<Bytes>, std::io::Error>> + Send + 'static,
{
    Response::builder()
        .status(200)
        .header(CONTENT_TYPE, "text/event-stream")
        .body(StreamBody::new(stream).boxed_unsync())
        .unwrap()
}

fn pieces_frames(
    deltas: &[Value],
    reason: Option<&'static str>,
    breaks: bool,
) -> Vec<Result<Frame<Bytes>, std::io::Error>> {
    let mut frames = vec![Ok(Frame::data(Bytes::from_static(b": still there\n\n")))];
    for delta in deltas {
        let value = json!({"choices": [{"delta": delta, "finish_reason": null}]});
        frames.push(Ok(Frame::data(Bytes::from(format!("data: {value}\n\n")))));
    }
    if breaks {
        frames.push(Err(std::io::Error::other("connection broke off")));
        return frames;
    }
    if let Some(reason) = reason {
        let value = json!({"choices": [{"delta": {}, "finish_reason": reason}]});
        frames.push(Ok(Frame::data(Bytes::from(format!("data: {value}\n\n")))));
    }
    frames.push(Ok(Frame::data(Bytes::from_static(
        b"data: {\"choices\": [], \"usage\": {}}\n\ndata: [DONE]\n\n",
    ))));
    frames
}

fn forever_frames() -> impl Stream<Item = Result<Frame<Bytes>, std::io::Error>> + Send + 'static {
    stream::unfold(0u64, |count| async move {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let chunk = b"data: {\"choices\": [{\"delta\": {\"content\": \" \"}}]}\n\n";
        Some((Ok(Frame::data(Bytes::from_static(chunk))), count + 1))
    })
}

async fn handle(
    state: Arc<Mutex<State>>,
    request: Request<Incoming>,
) -> Result<Response<Body>, std::io::Error> {
    let method = request.method().to_string();
    let path = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_default();
    let authorization = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let bytes = request
        .into_body()
        .collect()
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?
        .to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let outcome = {
        let mut state = state.lock().unwrap();
        state.seen.push(Seen {
            method,
            path,
            authorization,
            body,
        });
        state.answers.pop_front()
    };
    let Some(outcome) = outcome else {
        return Ok(json_response(500, "no answer"));
    };
    match outcome {
        Outcome::Json { status, body } => Ok(json_response(status, &body)),
        Outcome::Fail => Err(std::io::Error::other("connection dropped")),
        Outcome::Delay { millis, text } => {
            {
                let mut state = state.lock().unwrap();
                state.now += 1;
                state.most = state.most.max(state.now);
            }
            tokio::time::sleep(Duration::from_millis(millis)).await;
            {
                let mut state = state.lock().unwrap();
                state.now -= 1;
            }
            let body = json!({
                "choices": [{"message": {"content": text}, "finish_reason": "stop"}],
            });
            Ok(json_response(200, &body.to_string()))
        }
        Outcome::Pieces {
            deltas,
            reason,
            breaks,
        } => Ok(sse_response(stream::iter(pieces_frames(
            &deltas, reason, breaks,
        )))),
        Outcome::Forever => Ok(sse_response(forever_frames())),
    }
}

#[derive(Clone, Default)]
struct Sleeps(Arc<Mutex<Vec<f64>>>);

impl Sleeps {
    fn callback(&self) -> Sleep {
        let slept = self.0.clone();
        Arc::new(move |seconds: f64| -> Pin<Box<dyn Future<Output = ()>>> {
            let slept = slept.clone();
            Box::pin(async move {
                slept.lock().unwrap().push(seconds);
            })
        })
    }

    fn list(&self) -> Vec<f64> {
        self.0.lock().unwrap().clone()
    }
}

struct Server {
    base_url: String,
    state: Arc<Mutex<State>>,
    sleeps: Sleeps,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn new(answers: Vec<Outcome>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            answers: answers.into(),
            seen: Vec::new(),
            now: 0,
            most: 0,
        }));
        let accepting = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let state = accepting.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |request| {
                        let state = state.clone();
                        async move { handle(state, request).await }
                    });
                    let _ = http1::Builder::new().serve_connection(io, service).await;
                });
            }
        });
        Server {
            base_url: format!("http://127.0.0.1:{port}/v1/"),
            state,
            sleeps: Sleeps::default(),
            task,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.state.lock().unwrap().seen.clone()
    }

    fn slept(&self) -> Vec<f64> {
        self.sleeps.list()
    }

    fn most(&self) -> usize {
        self.state.lock().unwrap().most
    }

    fn direct(&self, at_once: usize) -> Direct {
        Direct::new(
            &self.base_url,
            KEY,
            DirectOptions {
                at_once,
                sleep: self.sleeps.callback(),
            },
        )
    }

    async fn ask(
        &self,
        content: impl Into<Value>,
        options: AskOptions,
    ) -> Result<String, DirectError> {
        let direct = self.direct(8);
        let result = direct.ask("m", content.into(), options).await;
        direct.aclose().await;
        result
    }
}

#[tokio::test]
async fn test_the_question() {
    let server = Server::new(vec![
        said(Some("  Hello\n"), "stop"),
        said(Some("{}"), "stop"),
    ])
    .await;
    let answer = server
        .ask(
            "Hi?",
            AskOptions {
                max_tokens: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(answer, "Hello");
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(
        request.authorization.as_deref(),
        Some(format!("Bearer {KEY}").as_str())
    );
    let messages = json!([{"role": "user", "content": "Hi?"}]);
    assert_eq!(
        request.body,
        json!({"model": "m", "temperature": 0, "max_tokens": 5, "messages": messages})
    );

    let answer = server
        .ask(
            "Hi?",
            AskOptions {
                schema: Some(json!({"type": "object"})),
                effort: Some("low".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(answer, "{}");
    let seen = server.seen();
    assert_eq!(seen[1].body["reasoning_effort"], json!("low"));
    let wanted = json!({"name": "answer", "schema": {"type": "object"}, "strict": true});
    assert_eq!(
        seen[1].body["response_format"],
        json!({"type": "json_schema", "json_schema": wanted})
    );
}

#[tokio::test]
async fn test_a_picture() {
    let server = Server::new(vec![said(Some("Hello"), "stop")]).await;
    let direct = Rc::new(server.direct(8));
    let answer = Ocr::new(Rc::clone(&direct), "glm-ocr")
        .read(b"picture", Some(What::Table))
        .await
        .unwrap();
    direct.aclose().await;
    assert_eq!(answer, "Hello");
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(
        request.authorization.as_deref(),
        Some(format!("Bearer {KEY}").as_str())
    );
    let body = &request.body;
    assert_eq!(body["model"], "glm-ocr");
    assert_eq!(body["temperature"], 0);
    assert_eq!(body["max_tokens"], 8000);
    let messages = body["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    let content = messages[0]["content"].as_array().expect("content");
    let (picture, question) = (&content[0], &content[1]);
    let encoded = base64::engine::general_purpose::STANDARD.encode(b"picture");
    assert_eq!(
        picture["image_url"]["url"],
        format!("data:image/png;base64,{encoded}")
    );
    assert_eq!(
        question,
        &json!({"type": "text", "text": "Table Recognition:"})
    );
}

#[tokio::test]
async fn test_nothing_on_the_page() {
    let empty = Server::new(vec![said(Some(""), "stop")]).await;
    let missing = Server::new(vec![said(None, "stop")]).await;
    assert_eq!(
        empty.ask("x", AskOptions::default()).await.unwrap(),
        ""
    );
    assert_eq!(
        missing.ask("x", AskOptions::default()).await.unwrap(),
        ""
    );
}

#[tokio::test]
async fn test_it_is_tried_again() {
    let server = Server::new(vec![
        Outcome::Json {
            status: 429,
            body: String::new(),
        },
        Outcome::Fail,
        Outcome::Json {
            status: 503,
            body: String::new(),
        },
        said(Some("yes"), "stop"),
    ])
    .await;
    assert_eq!(
        server.ask("x", AskOptions::default()).await.unwrap(),
        "yes"
    );
    assert_eq!(server.slept(), vec![1.0, 2.0, 4.0]);
}

#[tokio::test]
async fn test_failures() {
    let cases: Vec<(Vec<Outcome>, &str, usize)> = vec![
        (
            vec![
                Outcome::Json {
                    status: 500,
                    body: "broken".to_string(),
                };
                4
            ],
            "500",
            4,
        ),
        (vec![Outcome::Fail; 4], "failed", 4),
        (
            vec![Outcome::Json {
                status: 400,
                body: format!("bad picture {}", "x".repeat(999)),
            }],
            "bad picture",
            1,
        ),
        (
            vec![Outcome::Json {
                status: 401,
                body: format!("wrong key {KEY}"),
            }],
            "401",
            1,
        ),
        (
            vec![Outcome::Json {
                status: 401,
                body: format!("{}{KEY}", "x".repeat(190)),
            }],
            "401",
            1,
        ),
        (
            vec![Outcome::Json {
                status: 200,
                body: format!("no json {KEY}"),
            }],
            "",
            1,
        ),
        (
            vec![Outcome::Json {
                status: 200,
                body: json!({"choices": []}).to_string(),
            }],
            "",
            1,
        ),
        (
            vec![Outcome::Json {
                status: 200,
                body: json!([1]).to_string(),
            }],
            "",
            1,
        ),
        (
            vec![said(Some("a a a a"), "length")],
            "cut off",
            1,
        ),
    ];
    for (answers, words, asked) in cases {
        let server = Server::new(answers).await;
        let error = server
            .ask("x", AskOptions::default())
            .await
            .unwrap_err();
        let text = error.to_string();
        let mut everything = format!("{error:?} {text}");
        let mut source: Option<&(dyn std::error::Error + 'static)> =
            std::error::Error::source(&error);
        while let Some(cause) = source {
            everything.push_str(&format!(" {cause} {cause:?}"));
            source = cause.source();
        }
        assert!(
            text.contains(words),
            "expected {words:?} in {text:?}"
        );
        assert!(text.chars().count() < 350, "too long: {text:?}");
        assert!(!everything.contains(&KEY[..8]), "key leaked: {everything:?}");
        assert_eq!(server.seen().len(), asked);
    }
}

#[tokio::test]
async fn test_only_some_at_once() {
    let server = Server::new(vec![
        Outcome::Delay {
            millis: 10,
            text: "x".to_string(),
        };
        7
    ])
    .await;
    let direct = server.direct(2);
    let asks = (0..7).map(|_| direct.ask("m", json!("x"), AskOptions::default()));
    let results = futures_util::future::join_all(asks).await;
    for result in results {
        assert_eq!(result.unwrap(), "x");
    }
    direct.aclose().await;
    assert_eq!(server.most(), 2);
}

#[tokio::test]
async fn test_listening_to_a_long_answer() {
    let heard = Rc::new(RefCell::new(Vec::new()));
    let sink = heard.clone();
    let server = Server::new(vec![pieces(
        vec![
            json!({"role": "assistant"}),
            json!({"reasoning_content": "Hm."}),
            json!({"content": " Grü"}),
            json!({"content": "ezi"}),
        ],
        Some("stop"),
        false,
    )])
    .await;
    let answer = server
        .ask(
            "Hi?",
            AskOptions {
                max_tokens: 5,
                heard: Some(Box::new(move |characters| {
                    sink.borrow_mut().push(characters);
                })),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(answer, "Grüezi");
    assert_eq!(*heard.borrow(), vec![0, 3, 7, 10, 10, 10]);
    let seen = server.seen();
    assert_eq!(seen[0].body["stream"], json!(true));
    assert_eq!(seen[0].body["max_tokens"], json!(5));
}

#[tokio::test]
async fn test_nothing_is_streamed_without_a_listener() {
    let server = Server::new(vec![said(Some("yes"), "stop")]).await;
    server.ask("x", AskOptions::default()).await.unwrap();
    let seen = server.seen();
    assert!(seen[0].body.get("stream").is_none());
}

#[tokio::test]
async fn test_an_answer_that_breaks_off_is_asked_for_again() {
    let cases = vec![
        Outcome::Json {
            status: 503,
            body: "busy".to_string(),
        },
        pieces(vec![json!({"content": "ha"})], Some("stop"), true),
        pieces(vec![json!({"content": "ha"})], None, false),
    ];
    for broken in cases {
        let server = Server::new(vec![
            broken,
            pieces(vec![json!({"content": "whole"})], Some("stop"), false),
        ])
        .await;
        let answer = server
            .ask(
                "x",
                AskOptions {
                    heard: Some(Box::new(|_| {})),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(answer, "whole");
        assert_eq!(server.slept(), vec![1.0]);
    }
}

#[tokio::test]
async fn test_a_streamed_answer_that_is_cut_off_or_wrong() {
    let cut_off = Server::new(vec![pieces(
        vec![json!({"content": "ha"})],
        Some("length"),
        false,
    )])
    .await;
    let error = cut_off
        .ask(
            "x",
            AskOptions {
                heard: Some(Box::new(|_| {})),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cut off"));

    let broken = Server::new(vec![Outcome::Json {
        status: 200,
        body: "data: {nonsense\n\n".to_string(),
    }])
    .await;
    let error = broken
        .ask(
            "x",
            AskOptions {
                heard: Some(Box::new(|_| {})),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not as expected"));

    let refused = Server::new(vec![Outcome::Json {
        status: 400,
        body: format!("bad {KEY}"),
    }])
    .await;
    let error = refused
        .ask(
            "x",
            AskOptions {
                heard: Some(Box::new(|_| {})),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("400"));
    assert!(!error.to_string().contains(KEY));
}

#[tokio::test]
async fn test_an_answer_without_an_end() {
    let server = Server::new(vec![Outcome::Forever]).await;
    let mut direct = server.direct(8);
    direct.longest = 0.05;
    let error = direct
        .ask(
            "m",
            json!("x"),
            AskOptions {
                heard: Some(Box::new(|_| {})),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not complete"));
    assert_eq!(server.seen().len(), 1);
    direct.aclose().await;
}
