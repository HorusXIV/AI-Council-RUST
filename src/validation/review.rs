//! Python module: `validation/review.py`.
//!
//! Who has to look at a change, and what a reviewer's answer means.

use std::sync::LazyLock;

use regex::Regex;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};

use crate::models::{AgentDef, Mode, ReviewNeed, Role, TaskContract, parse};
use crate::security::policy::Reach;
use crate::security::protected::redact;

fn deserialize_problem<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.is_empty() {
        return Err(de::Error::custom("String should have at least 1 character"));
    }
    Ok(value)
}

static VERDICT_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(approve|changes)$").expect("verdict pattern"));

fn deserialize_verdict<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if !VERDICT_PATTERN.is_match(&value) {
        return Err(de::Error::custom(
            "String should match pattern '^(approve|changes)$'",
        ));
    }
    Ok(value)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub line: Option<i64>,
    #[serde(deserialize_with = "deserialize_problem")]
    pub problem: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    #[serde(deserialize_with = "deserialize_verdict")]
    pub verdict: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

impl Verdict {
    pub fn approved(&self) -> bool {
        self.verdict == "approve"
    }

    /// As JSON of at most `limit` characters and without keys, so that nothing can break it later.
    pub fn stored(&self, limit: usize) -> String {
        let mut kept: Vec<Finding> = self
            .findings
            .iter()
            .map(|finding| Finding {
                file: redact(&finding.file),
                line: finding.line,
                problem: redact(&finding.problem),
            })
            .collect();
        loop {
            let text = serde_json::to_string(&Verdict {
                verdict: self.verdict.clone(),
                findings: kept.clone(),
            })
            .expect("serialize verdict");
            if text.chars().count() <= limit || kept.is_empty() {
                return text;
            }
            if kept.len() == 1 && kept[0].problem.chars().count() > limit / 4 {
                let problem: String = kept[0].problem.chars().take(limit / 4).collect();
                kept = vec![Finding {
                    file: String::new(),
                    line: kept[0].line,
                    problem,
                }];
            } else {
                kept.pop();
            }
        }
    }

    pub fn text(&self) -> String {
        let lines: Vec<String> = self
            .findings
            .iter()
            .map(|finding| {
                let line = finding
                    .line
                    .filter(|line| *line != 0)
                    .map_or_else(|| "?".to_string(), |line| line.to_string());
                format!("- {}:{}: {}", finding.file, line, finding.problem)
            })
            .collect();
        if lines.is_empty() {
            "no details given".to_string()
        } else {
            lines.join("\n")
        }
    }
}

pub fn required_review(contract: &TaskContract, touched_tooling: bool, mode: &Mode) -> ReviewNeed {
    let need = mode.review(contract.risk);
    if touched_tooling && need == ReviewNeed::None {
        ReviewNeed::Peer
    } else {
        need
    }
}

/// Independent reviewers, best first. High-risk work also needs another model than the author's.
pub fn eligible_reviewers<'a, I, F>(
    need: ReviewNeed,
    author: &AgentDef,
    agents: I,
    reach: F,
) -> Vec<AgentDef>
where
    I: IntoIterator<Item = &'a AgentDef>,
    F: Fn(&str) -> Reach,
{
    let mut found = Vec::new();
    for agent in agents {
        if agent.id == author.id
            || !matches!(
                agent.role,
                Role::SeniorReviewer | Role::JuniorReviewer | Role::Architect
            )
        {
            continue;
        }
        let premium = reach(&agent.id) == Reach::External;
        if need == ReviewNeed::Premium
            && (!premium
                || (agent.provider.as_str(), agent.model.as_str())
                    == (author.provider.as_str(), author.model.as_str()))
        {
            continue;
        }
        if need == ReviewNeed::Peer && premium {
            continue;
        }
        found.push(agent.clone());
    }
    let order = [Role::SeniorReviewer, Role::JuniorReviewer, Role::Architect];
    found.sort_by_key(|agent| {
        let rank = order
            .iter()
            .position(|role| *role == agent.role)
            .expect("reviewer role");
        (rank, agent.id.clone())
    });
    found
}

/// The last JSON object in the text, if it is a valid verdict. Anything unclear is not an approval.
pub fn parse_verdict(text: &str) -> Option<Verdict> {
    for (start, ch) in text.char_indices().rev() {
        if ch != '{' {
            continue;
        }
        let mut decoder = serde_json::Deserializer::from_str(&text[start..]);
        let value = match serde_json::Value::deserialize(&mut decoder) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if let Ok(verdict) = parse::<Verdict>(value) {
            return Some(verdict);
        }
    }
    None
}
