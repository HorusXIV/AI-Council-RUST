//! Python module: `documents/pages.py`.
//!
//! What is on each page of a PDF, judged by the output of the programs pdftotext and pdfimages.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::compat;

/// Letters and digits; a page with fewer and a large picture is a scan.
pub const FEW: usize = 50;
/// Square inches, a fifth of an A4 page.
pub const LARGE: f64 = 19.0;

/// `Kind` is a StrEnum in the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Text,
    /// Text and a large picture, which can hold more text.
    Mixed,
    /// Only a picture, or text that cannot be used.
    Scan,
    Empty,
}

impl Kind {
    pub const ALL: &'static [Self] = &[Self::Text, Self::Mixed, Self::Scan, Self::Empty];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Mixed => "mixed",
            Self::Scan => "scan",
            Self::Empty => "empty",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "text" => Ok(Self::Text),
            "mixed" => Ok(Self::Mixed),
            "scan" => Ok(Self::Scan),
            "empty" => Ok(Self::Empty),
            _ => Err(format!("{} is not a valid Kind", compat::repr_str(value))),
        }
    }
}

impl Serialize for Kind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Kind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(de::Error::custom)
    }
}

fn deserialize_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = i64::deserialize(deserializer)?;
    if value < 1 {
        return Err(de::Error::custom(
            "Input should be greater than or equal to 1",
        ));
    }
    Ok(value)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    #[serde(deserialize_with = "deserialize_number")]
    pub number: i64,
    pub kind: Kind,
    #[serde(default)]
    pub text: String,
}

fn is_python_space(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

fn split_whitespace(text: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = None;
    for (index, ch) in text.char_indices() {
        if is_python_space(ch) {
            if let Some(begin) = start.take() {
                fields.push(&text[begin..index]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        fields.push(&text[begin..]);
    }
    fields
}

/// `count` pages, numbered from 1. `text` is the output of `pdftotext -layout`, where each page ends with a form
/// feed; missing pages are empty. `images` is the output of `pdfimages -list`: two lines of heading, then a line for
/// each picture with the columns page, num, type, width, height, color, comp, bpc, enc, interp, object, ID, x-ppi,
/// y-ppi, size, ratio. Lines that do not fit are skipped.
///
/// A picture has the size width / x-ppi * height / y-ppi. It is large from LARGE square inches; the pictures of a page
/// are added up. Pictures of the type "smask" or "mask" do not count, nor do those with a ppi of 0.
///
/// Text cannot be used if more than a tenth of its characters without white space are U+FFFD, control characters or
/// from a private use area (Unicode categories Cc and Co); then `text` is empty, and the page is a SCAN even without a
/// large picture. Otherwise, with letters and digits counted by `str.isalnum`:
/// - SCAN: fewer than FEW, and a large picture. - MIXED: at least FEW, and a large picture.
/// - EMPTY: none, and no large picture. - TEXT: anything else.
/// `text` of a page has no spaces at the end of lines and no empty lines at the start and the end.
pub fn pages(count: i64, text: &str, images: &str) -> Vec<Page> {
    let parts: Vec<&str> = text.split('\x0c').collect();
    let areas = areas(images);
    if count <= 0 {
        return Vec::new();
    }
    (1..=count)
        .map(|number| {
            let raw = parts.get((number - 1) as usize).copied().unwrap_or("");
            page(number, raw, areas.get(&number).copied().unwrap_or(0.0))
        })
        .collect()
}

/// The total area of the counted pictures on each page.
fn areas(images: &str) -> HashMap<i64, f64> {
    let mut total = HashMap::new();
    let lines = compat::splitlines(images);
    for line in lines.into_iter().skip(2) {
        let fields = split_whitespace(line);
        if fields.len() < 9 {
            continue;
        }
        let kind = fields[2];
        let count = fields.len();
        let parsed = (
            fields[0].parse::<i64>(),
            fields[3].parse::<i64>(),
            fields[4].parse::<i64>(),
            fields[count - 4].parse::<f64>(),
            fields[count - 3].parse::<f64>(),
        );
        let (Ok(number), Ok(w), Ok(h), Ok(x), Ok(y)) = parsed else {
            continue;
        };
        if kind == "smask" || kind == "mask" || x == 0.0 || y == 0.0 {
            continue;
        }
        *total.entry(number).or_insert(0.0) += w as f64 / x * h as f64 / y;
    }
    total
}

/// One page from its raw text and the total area of its pictures.
fn page(number: i64, raw: &str, area: f64) -> Page {
    let text = clean(raw);
    if !usable(&text) {
        return Page {
            number,
            kind: Kind::Scan,
            text: String::new(),
        };
    }
    let words = text.chars().filter(|ch| ch.is_alphanumeric()).count();
    let kind = if area >= LARGE {
        if words >= FEW {
            Kind::Mixed
        } else {
            Kind::Scan
        }
    } else if words > 0 {
        Kind::Text
    } else {
        Kind::Empty
    };
    Page { number, kind, text }
}

/// Without spaces at the end of lines and without empty lines at the start and the end.
fn clean(text: &str) -> String {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.trim_end_matches(is_python_space))
        .collect();
    let start = lines
        .iter()
        .position(|line| !line.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map(|index| index + 1)
        .unwrap_or(start);
    if start >= end {
        return String::new();
    }
    lines[start..end].join("\n")
}

/// Whether at most a tenth of the non-whitespace characters are unusable.
fn usable(text: &str) -> bool {
    let mut chars = 0usize;
    let mut bad = 0usize;
    for ch in text.chars().filter(|ch| !is_python_space(*ch)) {
        chars += 1;
        if ch == '\u{fffd}'
            || matches!(
                get_general_category(ch),
                GeneralCategory::Control | GeneralCategory::PrivateUse
            )
        {
            bad += 1;
        }
    }
    bad * 10 <= chars
}
