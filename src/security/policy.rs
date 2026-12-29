//! Python module: `security/policy.py`.
//!
//! Which data may go to which provider. Everything that leaves this process asks here first.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

use crate::models::{DataPolicy, Job};

/// `Reach` is a StrEnum in the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reach {
    /// Nothing leaves this computer.
    Machine,
    /// Planet Express, an authorized endpoint for local_only data of eligible projects.
    Fhnw,
    /// Anthropic, OpenAI, Google.
    External,
}

impl Reach {
    pub const ALL: &'static [Self] = &[Self::Machine, Self::Fhnw, Self::External];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Fhnw => "fhnw",
            Self::External => "external",
        }
    }
}

impl fmt::Display for Reach {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Reach {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "machine" => Ok(Self::Machine),
            "fhnw" => Ok(Self::Fhnw),
            "external" => Ok(Self::External),
            _ => Err(format!(
                "{} is not a valid Reach",
                crate::compat::repr_str(value)
            )),
        }
    }
}

impl Serialize for Reach {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Reach {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub allowed: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PolicyViolation(pub String);

const STRICTNESS: [DataPolicy; 2] = [DataPolicy::ExternalAllowed, DataPolicy::LocalOnly];

/// The policy of something derived from several sources.
///
/// An unset source keeps the result unset, unless another one is `local_only`, the strictest there is.
pub fn strictest(policies: &[DataPolicy]) -> DataPolicy {
    if policies.contains(&DataPolicy::LocalOnly) {
        return DataPolicy::LocalOnly;
    }
    if policies.contains(&DataPolicy::Unset) || policies.is_empty() {
        return DataPolicy::Unset;
    }
    *policies
        .iter()
        .max_by_key(|policy| {
            STRICTNESS
                .iter()
                .position(|candidate| candidate == *policy)
                .expect("known data policy")
        })
        .expect("at least one policy")
}

/// The policy of a part of something: silent parts follow the whole, others may only be stricter.
pub fn inherit(parent: DataPolicy, own: DataPolicy) -> DataPolicy {
    if own == DataPolicy::Unset {
        parent
    } else {
        strictest(&[parent, own])
    }
}

pub fn judge(reach: Reach, policy: DataPolicy, job: &Job) -> Verdict {
    decide(reach, policy, job.fhnw_eligible)
}

pub fn decide(reach: Reach, policy: DataPolicy, fhnw_eligible: bool) -> Verdict {
    if reach == Reach::Machine {
        return Verdict {
            allowed: true,
            reason: String::new(),
        };
    }
    if reach == Reach::Fhnw {
        if fhnw_eligible {
            return Verdict {
                allowed: true,
                reason: String::new(),
            };
        }
        return Verdict {
            allowed: false,
            reason: "the configuration does not allow Planet Express (`fhnw_allowed`)".to_string(),
        };
    }
    if policy == DataPolicy::ExternalAllowed {
        return Verdict {
            allowed: true,
            reason: String::new(),
        };
    }
    Verdict {
        allowed: false,
        reason: format!(
            "data policy is {policy}, so it may not go to an external provider"
        ),
    }
}

pub fn require(reach: Reach, policy: DataPolicy, job: &Job) -> Result<(), PolicyViolation> {
    let verdict = judge(reach, policy, job);
    if !verdict.allowed {
        return Err(PolicyViolation(verdict.reason));
    }
    Ok(())
}
