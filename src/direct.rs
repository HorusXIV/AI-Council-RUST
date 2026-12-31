//! Python module: `direct.py`. Single questions to a model, without an agent: no tools, no files,
//! one text or one form as the answer.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;

pub const ATTEMPTS: usize = 4;
pub const TIMEOUT: f64 = 180.0;
pub const PAUSE: f64 = 60.0; // between two pieces of an answer that is listened to
pub const LONGEST: f64 = 900.0; // for all of it

const CONNECT_TIMEOUT: f64 = 10.0;

/// There is no answer. Says why, for a person, and never contains the key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct DirectError(pub String);

/// The pause between two attempts, `asyncio.sleep` in Python.
pub type Sleep = Arc<dyn Fn(f64) -> Pin<Box<dyn Future<Output = ()>>>>;

/// Called with the number of characters so far while an answer is listened to.
pub type Heard = Box<dyn FnMut(usize)>;

pub struct DirectOptions {
    pub at_once: usize,
    pub sleep: Sleep,
}

impl Default for DirectOptions {
    fn default() -> Self {
        DirectOptions {
            at_once: 8,
            sleep: Arc::new(|seconds: f64| -> Pin<Box<dyn Future<Output = ()>>> {
                Box::pin(tokio::time::sleep(Duration::from_secs_f64(seconds)))
            }),
        }
    }
}

pub struct AskOptions {
    pub schema: Option<Value>,
    pub max_tokens: usize,
    pub effort: Option<String>,
    pub heard: Option<Heard>,
}

impl Default for AskOptions {
    fn default() -> Self {
        AskOptions {
            schema: None,
            max_tokens: 8000,
            effort: None,
            heard: None,
        }
    }
}

/// `at_once` questions are asked at the same time, more have to wait. `sleep` is for tests.
pub struct Direct {
    url: String,
    key: String,
    sleep: Sleep,
    client: reqwest::Client,
    stream_client: reqwest::Client,
    room: Semaphore,
    /// How long all pieces of a listened-to answer may take, `LONGEST` in Python.
    pub longest: f64,
}

struct Reply {
    status: u16,
    body: String,
}

enum Shot {
    Reply(Reply),
    Transport(String),
    Fatal(DirectError),
}

enum ListenError {
    Direct(DirectError),
    Transport(String),
}

impl From<DirectError> for ListenError {
    fn from(error: DirectError) -> Self {
        ListenError::Direct(error)
    }
}

fn build_client(read_timeout: f64) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs_f64(CONNECT_TIMEOUT))
        .read_timeout(Duration::from_secs_f64(read_timeout))
        .build()
        .expect("build the HTTP client")
}

impl Direct {
    pub fn new(base_url: &str, key: &str, options: DirectOptions) -> Self {
        let DirectOptions { at_once, sleep } = options;
        Direct {
            url: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            key: key.to_string(),
            sleep,
            client: build_client(TIMEOUT),
            stream_client: build_client(PAUSE),
            room: Semaphore::new(at_once),
            longest: LONGEST,
        }
    }

    /// The answer without white space around it; "" if the model says nothing. `effort`: how long
    /// the model may think, such as "low" if a person waits for the answer (`reasoning_effort`).
    ///
    /// `heard` is for long answers for which somebody waits: the answer then comes piece by piece
    /// (`stream`), and it is called with the number of characters so far, with those that the model
    /// only thought. As long as something arrives it goes on, for at most `longest` seconds.
    pub async fn ask(
        &self,
        model: &str,
        content: Value,
        options: AskOptions,
    ) -> Result<String, DirectError> {
        let AskOptions {
            schema,
            max_tokens,
            effort,
            heard,
        } = options;
        let mut body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "temperature": 0,
            "messages": [{"role": "user", "content": content}],
        });
        if let Some(effort) = effort {
            body["reasoning_effort"] = Value::String(effort);
        }
        if let Some(schema) = schema {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {"name": "answer", "schema": schema, "strict": true},
            });
        }
        let _permit = self
            .room
            .acquire()
            .await
            .expect("the room semaphore is never closed");
        self.ask_until_answer(&body, heard).await
    }

    async fn ask_until_answer(
        &self,
        body: &Value,
        mut heard: Option<Heard>,
    ) -> Result<String, DirectError> {
        let mut problem = String::new();
        for attempt in 0..ATTEMPTS {
            let shot = if let Some(listener) = heard.as_deref_mut() {
                let limits = Duration::from_secs_f64(self.longest);
                match tokio::time::timeout(limits, self.listen(body, listener)).await {
                    Err(_) => Shot::Fatal(self.error(&format!(
                        "the answer was not complete after {:.0} minutes",
                        self.longest / 60.0
                    ))),
                    Ok(Ok(reply)) => Shot::Reply(reply),
                    Ok(Err(ListenError::Direct(error))) => Shot::Fatal(error),
                    Ok(Err(ListenError::Transport(message))) => Shot::Transport(message),
                }
            } else {
                self.post(body).await
            };
            match shot {
                Shot::Fatal(error) => return Err(error),
                Shot::Transport(message) => {
                    problem = format!("the request failed: {message}");
                }
                Shot::Reply(reply) => {
                    if reply.status == 200 {
                        return self.answer(&reply.body);
                    }
                    let visible = self.without_key(&reply.body);
                    problem = format!(
                        "the status {}: {}",
                        reply.status,
                        first_chars(&visible, 200)
                    );
                    if reply.status != 429 && reply.status < 500 {
                        return Err(self.error(&problem));
                    }
                }
            }
            if attempt + 1 < ATTEMPTS {
                let seconds = 2f64.powi(attempt as i32);
                (self.sleep)(seconds).await;
            }
        }
        Err(self.error(&problem))
    }

    async fn post(&self, body: &Value) -> Shot {
        let response = match self
            .client
            .post(&self.url)
            .bearer_auth(&self.key)
            .json(body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return Shot::Transport(error.to_string()),
        };
        let status = response.status().as_u16();
        match response.text().await {
            Ok(body) => Shot::Reply(Reply { status, body }),
            Err(error) => Shot::Transport(error.to_string()),
        }
    }

    /// The same answer as without `stream`, put together from its pieces.
    async fn listen(
        &self,
        body: &Value,
        heard: &mut dyn FnMut(usize),
    ) -> Result<Reply, ListenError> {
        let mut stream_body = body.clone();
        if let Some(object) = stream_body.as_object_mut() {
            object.insert("stream".to_string(), Value::Bool(true));
        }
        let response = self
            .stream_client
            .post(&self.url)
            .bearer_auth(&self.key)
            .json(&stream_body)
            .send()
            .await
            .map_err(|error| ListenError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        if status != 200 {
            let text = response
                .text()
                .await
                .map_err(|error| ListenError::Transport(error.to_string()))?;
            return Ok(Reply { status, body: text });
        }
        let mut stream = response.bytes_stream();
        let mut buffer: Vec<u8> = Vec::new();
        let mut said = String::new();
        let mut characters = 0usize;
        let mut reason: Option<Value> = None;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| ListenError::Transport(error.to_string()))?;
            buffer.extend_from_slice(&chunk);
            while let Some(position) = buffer.iter().position(|&byte| byte == b'\n') {
                let mut line: Vec<u8> = buffer.drain(..=position).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                let line = String::from_utf8_lossy(&line);
                self.process_line(&line, &mut said, &mut characters, &mut reason, heard)?;
            }
        }
        if !buffer.is_empty() {
            if buffer.last() == Some(&b'\r') {
                buffer.pop();
            }
            let line = String::from_utf8_lossy(&buffer);
            self.process_line(&line, &mut said, &mut characters, &mut reason, heard)?;
        }
        let Some(reason) = reason else {
            return Err(ListenError::Transport("the answer broke off".to_string()));
        };
        let answer = json!({
            "choices": [{"message": {"content": said}, "finish_reason": reason}],
        });
        Ok(Reply {
            status: 200,
            body: answer.to_string(),
        })
    }

    fn process_line(
        &self,
        line: &str,
        said: &mut String,
        characters: &mut usize,
        reason: &mut Option<Value>,
        heard: &mut dyn FnMut(usize),
    ) -> Result<(), DirectError> {
        if !line.starts_with("data:") {
            return Ok(());
        }
        let piece = line.strip_prefix("data:").unwrap_or("").trim();
        if piece == "[DONE]" {
            return Ok(());
        }
        let parsed: Value = serde_json::from_str(piece)
            .map_err(|_| self.error("the answer is not as expected"))?;
        let choice =
            choice_of(&parsed).map_err(|_| self.error("the answer is not as expected"))?;
        let (content, thought_len, finish) =
            parse_delta(choice).map_err(|_| self.error("the answer is not as expected"))?;
        said.push_str(&content);
        if let Some(finish) = finish {
            if py_truthy(&finish) {
                *reason = Some(finish);
            }
        }
        *characters += content.chars().count() + thought_len;
        heard(*characters);
        Ok(())
    }

    /// The text in a successful answer, or DirectError if it has not the expected form.
    fn answer(&self, text: &str) -> Result<String, DirectError> {
        let parsed: Value = serde_json::from_str(text)
            .map_err(|_| self.error("the answer is not as expected"))?;
        let object = parsed
            .as_object()
            .ok_or_else(|| self.error("the answer is not as expected"))?;
        let choices = object
            .get("choices")
            .and_then(Value::as_array)
            .ok_or_else(|| self.error("the answer is not as expected"))?;
        let choice = choices
            .first()
            .and_then(Value::as_object)
            .ok_or_else(|| self.error("the answer is not as expected"))?;
        let message = choice
            .get("message")
            .and_then(Value::as_object)
            .ok_or_else(|| self.error("the answer is not as expected"))?;
        let content = message
            .get("content")
            .ok_or_else(|| self.error("the answer is not as expected"))?;
        let reason = choice
            .get("finish_reason")
            .ok_or_else(|| self.error("the answer is not as expected"))?;
        if reason == &Value::String("length".to_string()) {
            return Err(self.error("the answer was cut off"));
        }
        match content {
            Value::Null => Ok(String::new()),
            Value::String(text) => Ok(text.trim().to_string()),
            _ => Err(self.error("the answer is not as expected")),
        }
    }

    fn error(&self, message: &str) -> DirectError {
        DirectError(self.without_key(message))
    }

    fn without_key(&self, text: &str) -> String {
        if self.key.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.key, "[key]")
        }
    }

    pub async fn aclose(&self) {}
}

fn choice_of(parsed: &Value) -> Result<&Value, ()> {
    let object = parsed.as_object().ok_or(())?;
    let choices = object.get("choices").ok_or(())?;
    if !py_truthy(choices) {
        return Ok(empty_object());
    }
    match choices {
        Value::Array(items) => Ok(items.first().ok_or(())?),
        _ => Err(()),
    }
}

fn empty_object() -> &'static Value {
    static EMPTY: OnceLock<Value> = OnceLock::new();
    EMPTY.get_or_init(|| Value::Object(Map::new()))
}

fn parse_delta(choice: &Value) -> Result<(String, usize, Option<Value>), ()> {
    let choice = choice.as_object().ok_or(())?;
    let delta = match choice.get("delta") {
        Some(value) if py_truthy(value) => Some(value.as_object().ok_or(())?),
        _ => None,
    };
    let get = |key: &str| delta.and_then(|object| object.get(key));
    let content = match get("content") {
        Some(value) if py_truthy(value) => value.as_str().ok_or(())?.to_string(),
        _ => String::new(),
    };
    let thought = match get("reasoning_content") {
        Some(value) if py_truthy(value) => Some(value),
        _ => match get("reasoning") {
            Some(value) if py_truthy(value) => Some(value),
            _ => None,
        },
    };
    let thought_len = match thought {
        None => 0,
        Some(Value::String(text)) => text.chars().count(),
        Some(Value::Array(items)) => items.len(),
        Some(Value::Object(items)) => items.len(),
        Some(_) => return Err(()),
    };
    let finish = choice.get("finish_reason").cloned();
    Ok((content, thought_len, finish))
}

fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

fn first_chars(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}
