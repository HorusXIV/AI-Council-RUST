//! Behavior of the Python standard library that several modules need.

use serde_json::Value;
use unicode_general_category::{GeneralCategory, get_general_category};

/// Serializes a JSON value like Python's `json.dumps` with its defaults:
/// `ensure_ascii=True`, `allow_nan=True` and separators `", "` and `": "`.
pub fn json_dumps(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

fn write_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                out.push_str(&value.to_string());
            } else if let Some(value) = number.as_u64() {
                out.push_str(&value.to_string());
            } else if let Some(value) = number.as_f64() {
                out.push_str(&python_float(value));
            } else {
                out.push_str(&number.to_string());
            }
        }
        Value::String(text) => write_json_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(entries) => {
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_json_string(key, out);
                out.push_str(": ");
                write_json(item, out);
            }
            out.push('}');
        }
    }
}

fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (' '..='~').contains(&c) => out.push(c),
            c => {
                let code = c as u32;
                if code <= 0xffff {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    let value = code - 0x10000;
                    let high = 0xd800 + (value >> 10);
                    let low = 0xdc00 + (value & 0x3ff);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// Formats a finite float like Python's `repr`, which `json.dumps` uses.
fn python_float(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value == 0.0 {
        return format!("{sign}0.0");
    }
    // serde_json's float formatter uses the shortest round-trip digits with
    // Python's tie-breaking, unlike Rust's `{:e}`.
    let shortest = serde_json::Number::from_f64(value.abs())
        .expect("finite")
        .to_string();
    let (mantissa, exponent_part) = match shortest.find(['e', 'E']) {
        Some(index) => (&shortest[..index], &shortest[index + 1..]),
        None => (shortest.as_str(), "0"),
    };
    let exponent_part: i32 = exponent_part.parse().expect("decimal exponent");
    let dot = mantissa.find('.').unwrap_or(mantissa.len());
    let fractional = if dot < mantissa.len() {
        mantissa.len() - dot - 1
    } else {
        0
    };
    let raw: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    let leading = raw
        .bytes()
        .position(|byte| byte != b'0')
        .expect("nonzero float");
    let significant = &raw[leading..];
    let trailing = significant
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'0')
        .count();
    let digits = &significant[..significant.len() - trailing];
    let before_dot = raw.len() - fractional;
    let exponent = (before_dot as i32 - 1 - leading as i32) + exponent_part;
    let body = if exponent < -4 || exponent >= 16 {
        let fraction = if digits.len() == 1 {
            digits.to_string()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        let sign_of_exponent = if exponent < 0 { '-' } else { '+' };
        format!("{fraction}e{sign_of_exponent}{:02}", exponent.abs())
    } else if exponent >= 0 {
        let point = exponent as usize + 1;
        if digits.len() <= point {
            format!("{}{}.0", digits, "0".repeat(point - digits.len()))
        } else {
            format!("{}.{}", &digits[..point], &digits[point..])
        }
    } else {
        format!("0.{}{}", "0".repeat((-exponent - 1) as usize), digits)
    };
    format!("{sign}{body}")
}

/// Python's `str.isprintable`: every character is printable except those in
/// Unicode's Other and Separator categories, with the ASCII space as exception.
pub fn is_printable(ch: char) -> bool {
    match get_general_category(ch) {
        GeneralCategory::SpaceSeparator => ch == ' ',
        GeneralCategory::LineSeparator | GeneralCategory::ParagraphSeparator => false,
        GeneralCategory::Control
        | GeneralCategory::Format
        | GeneralCategory::Surrogate
        | GeneralCategory::PrivateUse
        | GeneralCategory::Unassigned => false,
        _ => true,
    }
}

/// Python's `str.splitlines`: splits at every line boundary and leaves the
/// boundaries out; trailing boundaries do not add an empty last line.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let boundary = matches!(
            ch,
            '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        lines.push(&text[start..index]);
        if ch == '\r' {
            if let Some(&(next, '\n')) = chars.peek() {
                chars.next();
                start = next + 1;
                continue;
            }
        }
        start = index + ch.len_utf8();
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Python's `repr` of a string, including quote choice and escapes.
pub fn repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if is_printable(c) => out.push(c),
            c => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
        }
    }
    out.push(quote);
    out
}

/// Python's `shlex.quote`.
pub fn shell_quote(text: &str) -> String {
    let safe = |ch: char| {
        ch.is_ascii_alphanumeric() || matches!(ch, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
    };
    if !text.is_empty() && text.chars().all(safe) {
        return text.to_string();
    }
    let mut out = String::from("'");
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Python's `format(number, ',')`.
pub fn thousands(number: i64) -> String {
    let mut out = String::new();
    if number < 0 {
        out.push('-');
    }
    let digits = number.unsigned_abs().to_string();
    let first = digits.len() % 3;
    if first > 0 {
        out.push_str(&digits[..first]);
    }
    for (index, chunk) in digits.as_bytes()[first..].chunks(3).enumerate() {
        if first > 0 || index > 0 {
            out.push(',');
        }
        out.push_str(std::str::from_utf8(chunk).expect("ASCII digits"));
    }
    out
}

/// Python's `round(float)`: rounds to the nearest integer, ties to even.
pub fn round_half_even(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// Python's `urllib.parse.quote(text, safe=safe)` with UTF-8 and strict errors.
pub fn percent_encode(text: &str, safe: &str) -> String {
    let safe_bytes: Vec<u8> = safe.bytes().filter(|b| b.is_ascii()).collect();
    let mut out = String::new();
    for byte in text.as_bytes() {
        let always = byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'.' | b'-' | b'~');
        if always || safe_bytes.contains(byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Decodes bytes from a program such as git, replacing bytes that are not UTF-8.
///
/// Python decodes such output with the `surrogateescape` error handler, which
/// maps each invalid byte 0x80..=0xFF to a lone surrogate U+DC80..=U+DCFF.
/// Rust strings cannot hold lone surrogates, so this replacement emits U+FFFD
/// for each invalid byte and always returns valid UTF-8. Valid UTF-8, including
/// non-ASCII characters, is unchanged.
pub fn decode_surrogate(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                out.push_str(std::str::from_utf8(&rest[..valid]).expect("valid prefix"));
                out.push('\u{fffd}');
                rest = &rest[valid + 1..];
            }
        }
    }
    out
}
