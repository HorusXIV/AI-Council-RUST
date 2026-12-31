//! Python module: `adapters/formats.py`.
//!
//! What the programs of the premium providers print, turned into one form. Pure functions; nothing is started here.

use std::collections::HashSet;
use std::sync::LazyLock;

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::compat;
use crate::models::{Invalid, Outcome, Usage, parse};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allowance {
    /// such as "5 hours", "7 days" or the provider's own word
    pub name: String,
    #[serde(deserialize_with = "deserialize_used")]
    pub used: f64,
    #[serde(default)]
    pub resets_at: Option<f64>,
}

impl Allowance {
    pub fn left(&self) -> String {
        format!("{}: {} left", self.name, percent_left(self.used))
    }
}

fn percent_left(used: f64) -> String {
    format!("{}%", compat::round_half_even((1.0 - used) * 100.0))
}

fn deserialize_used<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(serde::de::Error::custom(
            "Input should be greater than or equal to 0 and less than or equal to 1",
        ));
    }
    Ok(value)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Said {
    pub outcome: Outcome,
    #[serde(default)]
    pub text: String,
    /// the answer that follows the JSON schema, if there is one
    #[serde(default)]
    pub structured: Option<Value>,
    #[serde(default)]
    pub usage: Usage,
    /// what the model could use or did use, apart from answering
    #[serde(default)]
    pub tools: Vec<String>,
    /// until when the call was paid extra, None if not said
    #[serde(default)]
    pub paid: Vec<Option<f64>>,
    /// why the program must not be used again before a person has looked at it, apart from `tools`
    #[serde(rename = "unsafe", default)]
    pub r#unsafe: String,
    /// what went wrong, for a person
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub retry_at: Option<f64>,
    #[serde(default)]
    pub allowances: Vec<Allowance>,
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(raw) => {
            let parsed = raw.as_f64()?;
            if parsed.is_finite() {
                Some(parsed)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn count(value: Option<&Value>) -> i64 {
    match number(value) {
        Some(value) => {
            let whole = value.trunc();
            if whole <= 0.0 { 0 } else { whole as i64 }
        }
        None => 0,
    }
}

fn used(value: f64) -> f64 {
    let clamped = value.clamp(0.0, 1.0);
    format!("{clamped:.4}")
        .parse::<f64>()
        .expect("formatted finite number")
}

const UNKNOWN_TOOLS: &str = "the program did not say which tools it had";
const CLAUDE_WINDOWS: &[(&str, &str)] = &[("five_hour", "5 hours"), ("seven_day", "7 days")];

fn allowance(name: impl Into<String>, amount: f64, resets_at: Option<f64>) -> Allowance {
    Allowance {
        name: name.into(),
        used: used(amount),
        resets_at,
    }
}

fn json_objects(output: &str) -> Vec<Map<String, Value>> {
    let mut events = Vec::new();
    for line in compat::splitlines(output) {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            if let Value::Object(event) = value {
                events.push(event);
            }
        }
    }
    events
}

fn claude_resets(value: Option<&Value>) -> Option<f64> {
    let mut resets = number(value)?;
    if resets > 1e11 {
        resets /= 1000.0;
    }
    Some(resets)
}

fn first_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn last_chars(text: &str, max: usize) -> String {
    let length = text.chars().count();
    if length <= max {
        text.to_string()
    } else {
        text.chars().skip(length - max).collect()
    }
}

fn claude_detail(result: Option<&Map<String, Value>>) -> String {
    let Some(result) = result else {
        return String::new();
    };
    if let Some(text) = result.get("result").and_then(Value::as_str) {
        if !text.is_empty() {
            return first_chars(text, 500);
        }
    }
    if let Some(errors) = result.get("errors").and_then(Value::as_array) {
        let texts: Vec<&str> = errors
            .iter()
            .filter_map(Value::as_str)
            .filter(|entry| !entry.is_empty())
            .collect();
        if !texts.is_empty() {
            return first_chars(&texts.join("; "), 500);
        }
    }
    String::new()
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => compat::repr_str(text),
        Value::Number(number) => number.to_string(),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(python_repr).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::Object(entries) => {
            let rendered: Vec<String> = entries
                .iter()
                .map(|(key, item)| format!("{}: {}", compat::repr_str(key), python_repr(item)))
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
    }
}

fn python_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => python_repr(other),
    }
}

fn push_unique(items: &mut Vec<String>, value: String) {
    if !items.contains(&value) {
        items.push(value);
    }
}

pub fn parse_claude(output: &str, exit_code: i64) -> Said {
    let mut offered: Option<Vec<String>> = None;
    let mut used_tools: Vec<String> = Vec::new();
    let mut unsafe_reason = String::new();
    let mut last_rate: Map<String, Value> = Map::new();
    let mut paid: Vec<Option<f64>> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut result: Option<Map<String, Value>> = None;

    for event in json_objects(output) {
        let kind = event.get("type").and_then(Value::as_str);
        if kind == Some("system") && event.get("subtype").and_then(Value::as_str) == Some("init") {
            let offered_list = offered.get_or_insert_with(Vec::new);
            if let Some(source) = event.get("apiKeySource").and_then(Value::as_str) {
                if source != "none" {
                    unsafe_reason = format!(
                        "Claude used an API key ({source}), which costs extra, instead of the subscription"
                    );
                }
            }
            let names = event.get("tools");
            if let Some(items) = names.and_then(Value::as_array) {
                for name in items {
                    if let Some(name) = name.as_str() {
                        if name != "StructuredOutput" {
                            offered_list.push(name.to_string());
                        }
                    }
                }
            }
            let servers = event.get("mcp_servers");
            if let Some(items) = servers.and_then(Value::as_array) {
                for server in items {
                    let name = match server {
                        Value::Object(fields) => python_str(fields.get("name")),
                        other => python_str(Some(other)),
                    };
                    offered_list.push(format!("mcp:{name}"));
                }
            }
            let readable = names
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().all(Value::is_string));
            let servers_valid = matches!(servers, None | Some(Value::Null) | Some(Value::Array(_)));
            if !readable || !servers_valid {
                if unsafe_reason.is_empty() {
                    unsafe_reason = UNKNOWN_TOOLS.to_string();
                }
            }
        } else if kind == Some("rate_limit_event") {
            if let Some(Value::Object(info)) = event.get("rate_limit_info") {
                last_rate = info.clone();
                if info.get("isUsingOverage") == Some(&Value::Bool(true)) {
                    paid.push(claude_resets(info.get("resetsAt")));
                }
            }
        } else if kind == Some("assistant") {
            if let Some(error) = event.get("error").and_then(Value::as_str) {
                if !error.is_empty() {
                    errors.push(error.to_string());
                }
            }
            let blocks = event
                .get("message")
                .and_then(Value::as_object)
                .and_then(|message| message.get("content"))
                .and_then(Value::as_array);
            if let Some(blocks) = blocks {
                for block in blocks {
                    if let Some(block) = block.as_object() {
                        if python_str(block.get("type")).ends_with("tool_use") {
                            used_tools.push(python_str(block.get("name")));
                        }
                    }
                }
            }
        } else if kind == Some("result") {
            result = Some(event.clone());
        }
    }

    let mut allowance_list: Vec<Allowance> = Vec::new();
    let utilization = number(last_rate.get("utilization"));
    let resets_at = claude_resets(last_rate.get("resetsAt"));
    if let Some(windows) = last_rate.get("unifiedWindows").and_then(Value::as_object) {
        for (name, window) in windows {
            if let Some(window) = window.as_object() {
                if let Some(amount) = number(window.get("utilization")) {
                    if amount >= 0.0 {
                        let words = CLAUDE_WINDOWS
                            .iter()
                            .find(|(key, _)| key == name)
                            .map(|(_, words)| (*words).to_string())
                            .unwrap_or_else(|| name.replace('_', " "));
                        allowance_list.push(allowance(
                            words,
                            amount,
                            claude_resets(window.get("resetsAt")),
                        ));
                    }
                }
            }
        }
    }
    if let Some(utilization) = utilization {
        if utilization >= 0.0 && allowance_list.is_empty() {
            allowance_list.push(allowance("plan limit", utilization, resets_at));
        }
    }

    let mut text = String::new();
    let mut structured: Option<Value> = None;
    let mut usage = Usage::default();
    if let Some(result) = &result {
        text = result
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        structured = result
            .get("structured_output")
            .filter(|value| !value.is_null())
            .cloned();
        let turns = count(result.get("num_turns"));
        let empty = Map::new();
        let tokens = result
            .get("usage")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        usage = Usage {
            requests: std::cmp::max(1, turns),
            input_tokens: count(tokens.get("input_tokens"))
                + count(tokens.get("cache_creation_input_tokens"))
                + count(tokens.get("cache_read_input_tokens")),
            output_tokens: count(tokens.get("output_tokens")),
        };
    }

    let status = result
        .as_ref()
        .and_then(|result| number(result.get("api_error_status")));
    let failed_result = result.as_ref().is_some_and(|result| {
        result.get("is_error") == Some(&Value::Bool(true))
            || result.get("subtype") != Some(&Value::String("success".to_string()))
    });
    let failed = result.is_none() || failed_result || exit_code != 0;
    let error_set: HashSet<&str> = if failed {
        errors.iter().map(String::as_str).collect()
    } else {
        HashSet::new()
    };
    let credits = !paid.is_empty()
        || last_rate.get("errorCode") == Some(&Value::String("credits_required".to_string()));

    let mut outcome = Outcome::Ok;
    let mut detail = String::new();
    let mut retry_at: Option<f64> = None;
    let has_error = |words: &[&str]| words.iter().any(|word| error_set.contains(word));
    if last_rate.get("status") == Some(&Value::String("rejected".to_string()))
        || !paid.is_empty()
        || has_error(&["rate_limit", "billing_error"])
        || status == Some(429.0)
    {
        outcome = Outcome::Quota;
        retry_at = if paid.is_empty() {
            resets_at
        } else {
            let known: Vec<f64> = paid.iter().filter_map(|end| *end).collect();
            if known.len() == paid.len() {
                known.into_iter().reduce(f64::max)
            } else {
                None
            }
        };
        detail = if credits {
            "the included usage is used up; more would cost extra".to_string()
        } else {
            "usage limit reached".to_string()
        };
    } else if has_error(&[
        "authentication_failed",
        "oauth_org_not_allowed",
        "account_on_hold",
    ]) || status == Some(401.0)
        || status == Some(403.0)
    {
        outcome = Outcome::Auth;
        detail = claude_detail(result.as_ref());
    } else if has_error(&["overloaded", "server_error"])
        || status.is_some_and(|value| value >= 500.0)
    {
        outcome = Outcome::Unavailable;
        detail = claude_detail(result.as_ref());
    } else if failed {
        outcome = Outcome::Error;
        detail = if let Some(result) = &result {
            claude_detail(Some(result))
        } else {
            format!(
                "Claude ended with exit code {exit_code}: {}",
                last_chars(output, 300)
            )
        };
    }
    if offered.is_none() && outcome == Outcome::Ok {
        unsafe_reason = UNKNOWN_TOOLS.to_string();
    }

    let mut tools: Vec<String> = Vec::new();
    for tool in offered.unwrap_or_default() {
        push_unique(&mut tools, tool);
    }
    for tool in used_tools {
        if tool != "StructuredOutput" {
            push_unique(&mut tools, tool);
        }
    }
    Said {
        outcome,
        text,
        structured,
        usage,
        tools,
        paid,
        r#unsafe: unsafe_reason,
        detail,
        retry_at,
        allowances: allowance_list,
    }
}

fn unwrap_codex_message(message: &str) -> String {
    let mut current = message.to_string();
    for _ in 0..5 {
        let Ok(parsed) = serde_json::from_str::<Value>(&current) else {
            return current;
        };
        let Some(parsed) = parsed.as_object() else {
            return current;
        };
        let Some(error) = parsed.get("error").and_then(Value::as_object) else {
            return current;
        };
        let Some(inner) = error.get("message").and_then(Value::as_str) else {
            return current;
        };
        if inner.is_empty() {
            return current;
        }
        current = inner.to_string();
    }
    current
}

fn codex_failure_outcome(message: &str) -> Outcome {
    let lowered = message.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lowered.contains(word));
    if has(&["usage limit", "rate limit", "quota", "429"]) {
        return Outcome::Quota;
    }
    if has(&[
        "401",
        "403",
        "unauthorized",
        "log in",
        "login",
        "token expired",
    ]) {
        return Outcome::Auth;
    }
    if has(&[
        "500",
        "502",
        "503",
        "504",
        "overloaded",
        "at capacity",
        "timed out",
        "connection",
    ]) {
        return Outcome::Unavailable;
    }
    Outcome::Error
}

pub fn parse_codex(output: &str, exit_code: i64) -> Said {
    let mut text = String::new();
    let mut tools: Vec<String> = Vec::new();
    let mut requests = 0i64;
    let mut input_tokens = 0i64;
    let mut output_tokens = 0i64;
    let mut message = String::new();
    let mut turn_failed = false;
    let mut turn_completed = false;
    let ignored = ["reasoning", "error", "todo_list", "agent_message"];

    for event in json_objects(output) {
        let kind = event.get("type").and_then(Value::as_str);
        if matches!(
            kind,
            Some("item.started" | "item.updated" | "item.completed")
        ) {
            let Some(item) = event.get("item").and_then(Value::as_object) else {
                continue;
            };
            let Some(item_type) = item.get("type").and_then(Value::as_str) else {
                continue;
            };
            if item_type == "agent_message" {
                if let Some(answer) = item.get("text").and_then(Value::as_str) {
                    if kind == Some("item.completed") {
                        text = answer.to_string();
                    }
                }
            } else if !ignored.contains(&item_type) && !tools.iter().any(|tool| tool == item_type) {
                tools.push(item_type.to_string());
            }
        } else if kind == Some("turn.completed") {
            turn_completed = true;
            requests += 1;
            if let Some(tokens) = event.get("usage").and_then(Value::as_object) {
                input_tokens += count(tokens.get("input_tokens"));
                output_tokens += count(tokens.get("output_tokens"));
            }
        } else if kind == Some("turn.failed") {
            turn_failed = true;
            if let Some(error) = event.get("error").and_then(Value::as_object) {
                if let Some(message_text) = error.get("message").and_then(Value::as_str) {
                    if !message_text.is_empty() {
                        message = unwrap_codex_message(message_text);
                    }
                }
            }
        } else if kind == Some("error") {
            if let Some(message_text) = event.get("message").and_then(Value::as_str) {
                if !message_text.is_empty() {
                    message = unwrap_codex_message(message_text);
                }
            }
        }
    }

    let structured = match serde_json::from_str::<Value>(&text) {
        Ok(value @ Value::Object(_)) => Some(value),
        _ => None,
    };
    let usage = Usage {
        requests,
        input_tokens,
        output_tokens,
    };
    let mut outcome = Outcome::Ok;
    let mut detail = String::new();
    if turn_failed || !turn_completed || exit_code != 0 {
        if !message.is_empty() {
            outcome = codex_failure_outcome(&message);
            detail = first_chars(&message, 500);
        } else {
            outcome = Outcome::Error;
            detail = format!(
                "Codex ended with exit code {exit_code}: {}",
                last_chars(output, 300)
            );
        }
    }
    Said {
        outcome,
        text,
        structured,
        usage,
        tools,
        paid: Vec::new(),
        r#unsafe: String::new(),
        detail,
        retry_at: None,
        allowances: Vec::new(),
    }
}

fn plural(count: i64, word: &str) -> String {
    if count == 1 {
        format!("{count} {word}")
    } else {
        format!("{count} {word}s")
    }
}

fn format_g(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let precision = 6usize;
    let exponent = value.abs().log10().floor() as i32;
    if exponent < -4 || exponent >= precision as i32 {
        let rendered = format!("{:.*e}", precision - 1, value);
        let (mantissa, power) = rendered.split_once('e').unwrap_or((&rendered, "0"));
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        let power: i32 = power.parse().unwrap_or(0);
        let sign = if power < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", power.abs())
    } else {
        let decimals = (precision as i32 - exponent - 1).max(0) as usize;
        let rendered = format!("{value:.decimals$}");
        if rendered.contains('.') {
            rendered
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_string()
        } else {
            rendered
        }
    }
}

fn window_name(fallback: &str, duration: Option<&Value>) -> String {
    let Some(minutes) = number(duration) else {
        return fallback.to_string();
    };
    if !minutes.is_finite() || minutes.fract() != 0.0 {
        return format!("{} minutes", format_g(minutes));
    }
    let whole = minutes as i64;
    if whole > 0 && whole % 1440 == 0 {
        return plural(whole / 1440, "day");
    }
    if whole > 0 && whole % 60 == 0 {
        return plural(whole / 60, "hour");
    }
    plural(whole, "minute")
}

pub fn codex_allowances(result: &Value) -> (Vec<Allowance>, bool) {
    let Some(result) = result.as_object() else {
        return (Vec::new(), true);
    };
    let rate = result.get("rateLimits");
    let mut allowed = result.get("ordinaryUsageAllowed") != Some(&Value::Bool(false));
    let mut found: Vec<Allowance> = Vec::new();
    if let Some(rate) = rate.and_then(Value::as_object) {
        if rate
            .get("rateLimitReachedType")
            .is_some_and(|value| !value.is_null())
        {
            allowed = false;
        }
        for key in ["primary", "secondary"] {
            let Some(window) = rate.get(key).and_then(Value::as_object) else {
                continue;
            };
            let Some(percent) = number(window.get("usedPercent")) else {
                continue;
            };
            let name = window_name(key, window.get("windowDurationMins"));
            let resets_at = number(window.get("resetsAt"));
            found.push(allowance(name, percent / 100.0, resets_at));
            if percent >= 100.0 {
                allowed = false;
            }
        }
    }
    (found, allowed)
}

fn parse_iso_timestamp(text: &str) -> Option<f64> {
    if let Ok(moment) = DateTime::parse_from_rfc3339(text) {
        return Some(
            moment.timestamp() as f64 + moment.timestamp_subsec_nanos() as f64 / 1_000_000_000.0,
        );
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%:z",
        "%Y-%m-%dT%H:%M%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%:z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%z",
    ] {
        if let Ok(moment) = DateTime::parse_from_str(text, format) {
            return Some(
                moment.timestamp() as f64
                    + moment.timestamp_subsec_nanos() as f64 / 1_000_000_000.0,
            );
        }
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(moment) = NaiveDateTime::parse_from_str(text, format) {
            return Some(
                moment.and_utc().timestamp() as f64
                    + moment.and_utc().timestamp_subsec_nanos() as f64 / 1_000_000_000.0,
            );
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let moment = date.and_hms_opt(0, 0, 0)?.and_utc();
        return Some(moment.timestamp() as f64);
    }
    None
}

fn iso_time(value: Option<&Value>) -> Option<f64> {
    let text = value?.as_str()?;
    if text.is_empty() {
        return None;
    }
    let normalized = if text.ends_with('Z') || text.ends_with('z') {
        format!("{}+00:00", &text[..text.len() - 1])
    } else {
        text.to_string()
    };
    parse_iso_timestamp(&normalized)
}

fn known_time(text: &str) -> Result<(), String> {
    if iso_time(Some(&Value::String(text.to_string()))).is_none() {
        return Err("not a time".to_string());
    }
    Ok(())
}

fn antigravity_failure(words: &str, code: &Value) -> Outcome {
    let lowered = words.to_lowercase();
    let number = number(Some(code));
    let has = |choices: &[&str]| choices.iter().any(|word| lowered.contains(word));
    if has(&["quota", "rate limit", "resource_exhausted"]) || number == Some(429.0) {
        return Outcome::Quota;
    }
    if has(&[
        "authentication required",
        "authentication failed",
        "not signed in",
        "unauthenticated",
    ]) || number == Some(401.0)
        || number == Some(403.0)
    {
        return Outcome::Auth;
    }
    if has(&["overloaded", "unavailable"]) || number.is_some_and(|value| value >= 500.0) {
        return Outcome::Unavailable;
    }
    Outcome::Error
}

static FENCED_OBJECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)\A\s*```(?:json)?\n(.*)\n```\s*\z").expect("fenced object pattern")
});

fn only_object(text: &str) -> Option<Value> {
    let fenced = FENCED_OBJECT.captures(text);
    let body = match &fenced {
        Some(captures) => captures.get(1).map_or("", |group| group.as_str()),
        None => text,
    };
    match serde_json::from_str::<Value>(body) {
        Ok(value @ Value::Object(_)) => Some(value),
        _ => None,
    }
}

pub fn parse_antigravity(output: &str, exit_code: i64) -> Said {
    let mut started = false;
    let mut used_tools: Vec<String> = Vec::new();
    let mut unsafe_reason = String::new();
    let mut result: Option<Map<String, Value>> = None;

    for event in json_objects(output) {
        let kind = event.get("event").and_then(Value::as_str);
        if kind == Some("init") {
            started = true;
            let empty = Map::new();
            let body = event
                .get("init")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let names = body.get("tools");
            if !matches!(names, Some(Value::Array(items)) if items.iter().all(Value::is_string)) {
                if unsafe_reason.is_empty() {
                    unsafe_reason = UNKNOWN_TOOLS.to_string();
                }
            }
            let mode = body.get("permission_mode");
            if mode != Some(&Value::String("strict".to_string())) {
                if unsafe_reason.is_empty() {
                    unsafe_reason = format!(
                        "Antigravity runs with permission mode {}, which is unsafe",
                        python_str(mode)
                    );
                }
            }
            let agent = body.get("agent");
            if agent != Some(&Value::String("office".to_string())) {
                if unsafe_reason.is_empty() {
                    unsafe_reason = format!(
                        "Antigravity ran the agent {} instead of ours, which has no tools",
                        python_str(agent)
                    );
                }
            }
        } else if kind == Some("step_update") {
            let Some(body) = event.get("step_update").and_then(Value::as_object) else {
                continue;
            };
            if body
                .get("subagent_info")
                .is_some_and(|value| !value.is_null())
            {
                used_tools.push("subagent".to_string());
            }
            let tool_name = body.get("tool_name");
            let tool_info = body.get("tool_info");
            if body.get("step_type") == Some(&Value::String("tool".to_string()))
                || body.contains_key("tool_name")
                || body.contains_key("tool_info")
            {
                let mut name = tool_name
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string);
                if name.is_none() {
                    if let Some(tool_info) = tool_info.and_then(Value::as_object) {
                        if let Some(inner) = tool_info
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|inner| !inner.is_empty())
                        {
                            name = Some(inner.to_string());
                        }
                    }
                }
                used_tools.push(name.unwrap_or_else(|| "unknown tool".to_string()));
            }
        } else if kind == Some("result") {
            if let Some(inner) = event.get("result").and_then(Value::as_object) {
                result = Some(inner.clone());
            } else {
                result = Some(event.clone());
            }
        }
    }

    let mut text = String::new();
    let mut structured: Option<Value> = None;
    let mut usage = Usage::default();
    let mut status = Value::Null;
    if let Some(result) = &result {
        text = result
            .get("response")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        structured = only_object(&text);
        let empty = Map::new();
        let tokens = result
            .get("usage")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let output_tokens =
            count(tokens.get("output_tokens")) + count(tokens.get("thinking_tokens"));
        let input_tokens = std::cmp::max(
            count(tokens.get("input_tokens")),
            count(tokens.get("total_tokens")) - output_tokens,
        );
        let requests = std::cmp::max(1, count(result.get("num_turns")));
        usage = Usage {
            requests,
            input_tokens,
            output_tokens,
        };
        status = result.get("status").cloned().unwrap_or(Value::Null);
    }

    let mut outcome = Outcome::Ok;
    let mut detail = String::new();
    if result.is_none() {
        outcome = antigravity_failure(output, &Value::Null);
        detail = first_chars(
            &format!(
                "Antigravity ended with exit code {exit_code}: {}",
                last_chars(output, 300)
            ),
            500,
        );
    } else if status != Value::String("SUCCESS".to_string()) || exit_code != 0 {
        let result = result.as_ref().expect("result is present");
        let error = result.get("error");
        let mut words = String::new();
        let mut code = Value::Null;
        if let Some(text) = error.and_then(Value::as_str) {
            words = text.to_string();
        } else if let Some(error) = error.and_then(Value::as_object) {
            if let Some(message) = error.get("message").and_then(Value::as_str) {
                words = message.to_string();
            }
            code = error.get("code").cloned().unwrap_or(Value::Null);
        }
        outcome = antigravity_failure(&words, &code);
        let message = if words.is_empty() {
            format!(
                "Antigravity ended with the status {}",
                python_str(Some(&status))
            )
        } else {
            words
        };
        detail = first_chars(&message, 500);
    } else if structured.is_none() {
        outcome = Outcome::Error;
        detail = "the answer does not have the form that was asked for".to_string();
    }

    if !started && outcome == Outcome::Ok {
        unsafe_reason = UNKNOWN_TOOLS.to_string();
    }
    let mut tools: Vec<String> = Vec::new();
    for tool in used_tools {
        push_unique(&mut tools, tool);
    }
    Said {
        outcome,
        text,
        structured,
        usage,
        tools,
        paid: Vec::new(),
        r#unsafe: unsafe_reason,
        detail,
        retry_at: None,
        allowances: Vec::new(),
    }
}

pub fn antigravity_allowances(report: &Value) -> Vec<Allowance> {
    let Some(report) = report.as_object() else {
        return Vec::new();
    };
    let command = report.get("command").and_then(Value::as_object);
    let data = command
        .and_then(|command| command.get("data"))
        .and_then(Value::as_object);
    let groups = data
        .and_then(|data| data.get("groups"))
        .and_then(Value::as_array);
    let Some(groups) = groups else {
        return Vec::new();
    };
    let mut found: Vec<Allowance> = Vec::new();
    for group in groups {
        let Some(group) = group.as_object() else {
            continue;
        };
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        for bucket in buckets {
            let Some(bucket) = bucket.as_object() else {
                continue;
            };
            let ident = bucket.get("id").and_then(Value::as_str);
            let fraction = number(bucket.get("remaining_fraction"));
            let Some(ident) = ident.filter(|ident| !ident.is_empty()) else {
                continue;
            };
            let Some(fraction) = fraction else {
                continue;
            };
            let window = bucket.get("window").and_then(Value::as_str);
            let name = match window {
                Some(window) if !window.is_empty() => format!("{ident} ({window})"),
                _ => ident.to_string(),
            };
            found.push(allowance(
                name,
                1.0 - fraction,
                iso_time(bucket.get("reset_time")),
            ));
        }
    }
    found
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct Window {
    #[serde(rename = "usedPercent", deserialize_with = "deserialize_ge0")]
    used_percent: f64,
    #[serde(rename = "windowDurationMins", deserialize_with = "deserialize_gt0")]
    window_duration_mins: f64,
    #[serde(
        rename = "resetsAt",
        default,
        deserialize_with = "deserialize_option_gt0"
    )]
    resets_at: Option<f64>,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct RateLimits {
    #[serde(default)]
    primary: Option<Window>,
    #[serde(default)]
    secondary: Option<Window>,
    #[serde(rename = "rateLimitReachedType", default)]
    rate_limit_reached_type: Option<String>,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct CodexReport {
    #[serde(rename = "ordinaryUsageAllowed")]
    ordinary_usage_allowed: bool,
    #[serde(rename = "rateLimits")]
    rate_limits: RateLimits,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct Bucket {
    #[serde(deserialize_with = "deserialize_nonempty_string")]
    id: String,
    #[serde(default)]
    window: Option<String>,
    #[serde(
        rename = "remaining_fraction",
        deserialize_with = "deserialize_fraction"
    )]
    remaining_fraction: f64,
    #[serde(
        rename = "reset_time",
        default,
        deserialize_with = "deserialize_reset_time"
    )]
    reset_time: Option<String>,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct Group {
    buckets: Vec<Bucket>,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct Groups {
    groups: Vec<Group>,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct Command {
    data: Groups,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct AntigravityReport {
    command: Command,
}

fn deserialize_ge0<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || value < 0.0 {
        return Err(serde::de::Error::custom(
            "Input should be greater than or equal to 0",
        ));
    }
    Ok(value)
}

fn deserialize_gt0<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || value <= 0.0 {
        return Err(serde::de::Error::custom("Input should be greater than 0"));
    }
    Ok(value)
}

fn deserialize_option_gt0<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f64>, D::Error> {
    let value = Option::<f64>::deserialize(deserializer)?;
    if let Some(value) = value {
        if !value.is_finite() || value <= 0.0 {
            return Err(serde::de::Error::custom("Input should be greater than 0"));
        }
        return Ok(Some(value));
    }
    Ok(None)
}

fn deserialize_nonempty_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.is_empty() {
        return Err(serde::de::Error::custom(
            "String should have at least 1 character",
        ));
    }
    Ok(value)
}

fn deserialize_fraction<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(serde::de::Error::custom("Input should be between 0 and 1"));
    }
    Ok(value)
}

fn deserialize_reset_time<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    if let Some(text) = &value {
        known_time(text).map_err(serde::de::Error::custom)?;
    }
    Ok(value)
}

fn distinct(found: Vec<Allowance>) -> Result<Vec<Allowance>, String> {
    if found.is_empty() {
        return Err("no allowance, or two with the same name".to_string());
    }
    let mut names: HashSet<&str> = HashSet::new();
    for item in &found {
        if !names.insert(item.name.as_str()) {
            return Err("no allowance, or two with the same name".to_string());
        }
    }
    Ok(found)
}

fn validation_error(error: Invalid) -> String {
    error.to_string()
}

pub fn complete_codex_allowances(result: &Value) -> Result<(Vec<Allowance>, bool), String> {
    let _report: CodexReport = parse(result.clone()).map_err(validation_error)?;
    let (found, possible) = codex_allowances(result);
    Ok((distinct(found)?, possible))
}

pub fn complete_antigravity_allowances(report: &Value) -> Result<Vec<Allowance>, String> {
    let _report: AntigravityReport = parse(report.clone()).map_err(validation_error)?;
    distinct(antigravity_allowances(report))
}
