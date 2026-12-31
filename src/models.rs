//! Python module: `models.py`.
//!
//! Shared types. Everything that crosses a module or process boundary is defined here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Add;
use std::str::FromStr;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::compat;

/// The result of reading a model from JSON, with the path to what was wrong.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{path}: {reason}")]
pub struct Invalid {
    pub path: String,
    pub reason: String,
}

/// Deserializes a JSON value into a model, checking all limits and validators.
pub fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Invalid> {
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path().to_string();
        let reason = error.into_inner().to_string();
        Invalid { path, reason }
    })
}

pub fn now() -> f64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64(),
        Err(error) => -error.duration().as_secs_f64(),
    }
}

/// Sortable by creation time, unique, and safe in file names, unit names and git refs.
pub fn new_id(prefix: &str) -> String {
    let millis = (now() * 1000.0) as u64;
    let mut random = [0u8; 4];
    getrandom::fill(&mut random).expect("system randomness");
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{prefix}-{millis:011x}{token}")
}

macro_rules! string_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $($variant:ident => $text:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(&self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = String;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(format!(
                        "{} is not a valid {}",
                        compat::repr_str(value),
                        stringify!($name)
                    )),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                Self::from_str(&value).map_err(de::Error::custom)
            }
        }
    };
}

string_enum! {
    pub enum TaskState {
        Pending => "PENDING",
        Ready => "READY",
        Running => "RUNNING",
        WaitingMessage => "WAITING_MESSAGE",
        WaitingDependency => "WAITING_DEPENDENCY",
        WaitingQuota => "WAITING_QUOTA",
        NeedsHelp => "NEEDS_HELP",
        Validating => "VALIDATING",
        Reviewing => "REVIEWING",
        Completed => "COMPLETED",
        Failed => "FAILED",
        Cancelled => "CANCELLED",
        NeedsApproval => "NEEDS_APPROVAL",
    }
}

string_enum! {
    pub enum JobState {
        Active => "ACTIVE",
        Paused => "PAUSED",
        Finished => "FINISHED",
        Cancelled => "CANCELLED",
    }
}

string_enum! {
    pub enum TaskKind {
        Implement => "implement",
        Test => "test",
        Research => "research",
        Document => "document",
        Review => "review",
        Reply => "reply",
        Plan => "plan",
        Advice => "advice",
        Rescue => "rescue",
        Judge => "judge",
        Replan => "replan",
        ReplanReview => "replan_review",
        MilestonePlan => "milestone_plan",
    }
}

pub const INTERNAL: &[TaskKind] = &[
    TaskKind::Review,
    TaskKind::Reply,
    TaskKind::Advice,
    TaskKind::Rescue,
    TaskKind::Replan,
    TaskKind::ReplanReview,
];

pub const HELP: &[TaskKind] = &[TaskKind::Advice, TaskKind::Rescue];

pub const ALONE: &[&str] = &[
    "task.rescued",
    "task.restarted",
    "task.remarks",
    "task.unreviewed",
    "task.split",
    "job.replanned",
    "coffee.idea_adopted",
];

string_enum! {
    pub enum Role {
        Architect => "chief_architect",
        SeniorEngineer => "senior_engineer",
        SeniorReviewer => "senior_reviewer",
        Consultant => "research_consultant",
        JuniorDeveloper => "junior_developer",
        JuniorTester => "junior_tester",
        JuniorDebugger => "junior_debugger",
        JuniorExplorer => "junior_explorer",
        JuniorReviewer => "junior_reviewer",
        Documentation => "documentation_specialist",
        Ocr => "ocr_specialist",
    }
}

string_enum! {
    pub enum Level {
        Low => "low",
        Medium => "medium",
        High => "high",
    }
}

string_enum! {
    /// `UNSET` is a real value on purpose: nothing may silently turn it into a permission.
    pub enum DataPolicy {
        ExternalAllowed => "external_allowed",
        LocalOnly => "local_only",
        Unset => "unset",
    }
}

string_enum! {
    pub enum MessageType {
        Question => "question",
        Finding => "finding",
        Blocker => "blocker",
        Decision => "decision",
        ReviewRequest => "review_request",
        Handoff => "handoff",
        Answer => "answer",
    }
}

string_enum! {
    /// The types of Conventional Commits, the most important for a reader of the history first.
    pub enum ChangeType {
        Feat => "feat",
        Fix => "fix",
        Refactor => "refactor",
        Docs => "docs",
        Test => "test",
        Chore => "chore",
    }
}

string_enum! {
    pub enum Evidence {
        Observed => "observed",
        Inferred => "inferred",
    }
}

string_enum! {
    /// How one agent turn ended. Only OK leads to validation.
    pub enum Outcome {
        Ok => "ok",
        Error => "error",
        Timeout => "timeout",
        Quota => "quota",
        Unavailable => "unavailable",
        Auth => "auth",
        Budget => "budget",
        Cancelled => "cancelled",
        Interrupted => "interrupted",
    }
}

pub type RepoGlob = String;

/// Checks a repository-relative glob as `_relative_glob` does.
pub fn relative_glob(value: &str) -> Result<String, String> {
    let invalid = value.is_empty()
        || value.starts_with('/')
        || value.contains('\0')
        || value.split('/').any(|part| part == "..");
    if invalid {
        return Err(format!(
            "must be a relative path inside the repository: {}",
            compat::repr_str(value)
        ));
    }
    Ok(value.to_string())
}

struct ValidatedGlob(String);

impl<'de> Deserialize<'de> for ValidatedGlob {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        relative_glob(&value).map_err(de::Error::custom)?;
        Ok(Self(value))
    }
}

fn deserialize_globs<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<RepoGlob>, D::Error> {
    let values = Vec::<ValidatedGlob>::deserialize(deserializer)?;
    Ok(values.into_iter().map(|value| value.0).collect())
}

fn validate_str_len(value: &str, min: Option<usize>, max: Option<usize>) -> Result<(), String> {
    let length = value.chars().count();
    if let Some(min) = min {
        if length < min {
            let unit = if min == 1 { "character" } else { "characters" };
            return Err(format!("String should have at least {min} {unit}"));
        }
    }
    if let Some(max) = max {
        if length > max {
            let unit = if max == 1 { "character" } else { "characters" };
            return Err(format!("String should have at most {max} {unit}"));
        }
    }
    Ok(())
}

macro_rules! string_len_deserializer {
    ($name:ident, $min:expr, $max:expr) => {
        fn $name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
            let value = String::deserialize(deserializer)?;
            validate_str_len(&value, $min, $max).map_err(de::Error::custom)?;
            Ok(value)
        }
    };
}

string_len_deserializer!(deserialize_run, Some(1), None);
string_len_deserializer!(deserialize_objective, Some(1), Some(4000));
string_len_deserializer!(deserialize_specification, None, Some(60_000));
string_len_deserializer!(deserialize_title, Some(1), None);

static TASK_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,60}$").expect("task key pattern"));
static AGENT_ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{1,40}$").expect("agent id pattern"));

fn deserialize_task_key<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if !TASK_KEY_PATTERN.is_match(&value) {
        return Err(de::Error::custom(
            "String should match pattern '^[A-Za-z0-9_.-]{1,60}$'",
        ));
    }
    Ok(value)
}

fn deserialize_agent_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if !AGENT_ID_PATTERN.is_match(&value) {
        return Err(de::Error::custom(
            "String should match pattern '^[a-z][a-z0-9-]{1,40}$'",
        ));
    }
    Ok(value)
}

fn validate_int(value: i64, min: Option<i64>, max: Option<i64>) -> Result<(), String> {
    if let Some(min) = min {
        if value < min {
            return Err(format!("Input should be greater than or equal to {min}"));
        }
    }
    if let Some(max) = max {
        if value > max {
            return Err(format!("Input should be less than or equal to {max}"));
        }
    }
    Ok(())
}

macro_rules! int_deserializer {
    ($name:ident, $min:expr, $max:expr) => {
        fn $name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
            let value = i64::deserialize(deserializer)?;
            validate_int(value, $min, $max).map_err(de::Error::custom)?;
            Ok(value)
        }
    };
}

macro_rules! option_int_deserializer {
    ($name:ident, $min:expr, $max:expr) => {
        fn $name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
            let value = Option::<i64>::deserialize(deserializer)?;
            if let Some(number) = value {
                validate_int(number, $min, $max).map_err(de::Error::custom)?;
            }
            Ok(value)
        }
    };
}

int_deserializer!(deserialize_timeout, Some(1), Some(7200));
int_deserializer!(deserialize_max_attempts, Some(1), Some(10));
int_deserializer!(deserialize_turn_timeout, Some(10), Some(14_400));
option_int_deserializer!(deserialize_max_tokens, Some(1_000), None);
option_int_deserializer!(deserialize_max_requests, Some(1), None);
int_deserializer!(deserialize_junior_messages, Some(0), None);
int_deserializer!(deserialize_premium_messages, Some(0), None);
int_deserializer!(deserialize_max_children, Some(0), None);
int_deserializer!(deserialize_priority, Some(-100), Some(100));
int_deserializer!(deserialize_extensions, Some(0), Some(3));
int_deserializer!(deserialize_rescues, Some(0), Some(5));
int_deserializer!(deserialize_restarts, Some(0), Some(5));
option_int_deserializer!(deserialize_rounds, Some(0), None);

fn deserialize_tasks<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<TaskSpec>, D::Error> {
    let tasks = Vec::<TaskSpec>::deserialize(deserializer)?;
    let count = tasks.len();
    if count < 1 {
        return Err(de::Error::custom(format!(
            "List should have at least 1 item after validation, not {count}"
        )));
    }
    if count > 200 {
        return Err(de::Error::custom(format!(
            "List should have at most 200 items after validation, not {count}"
        )));
    }
    Ok(tasks)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationCommand {
    /// Shell command, run at the root of a fresh checkout
    #[serde(deserialize_with = "deserialize_run")]
    pub run: String,
    #[serde(
        default = "default_validation_timeout",
        deserialize_with = "deserialize_timeout"
    )]
    pub timeout: i64,
    /// Regex the output must contain.
    #[serde(default)]
    pub must_match: Option<String>,
}

fn default_validation_timeout() -> i64 {
    600
}

pub const SUBSCRIPTION_REQUESTS: i64 = 200;
pub const SUBSCRIPTION_TOKENS: i64 = 2_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    #[serde(
        default = "default_max_attempts",
        deserialize_with = "deserialize_max_attempts"
    )]
    pub max_attempts: i64,
    #[serde(
        default = "default_turn_timeout",
        deserialize_with = "deserialize_turn_timeout"
    )]
    pub turn_timeout: i64,
    /// None: as many as needed, but a subscription has a limit of its own
    #[serde(default, deserialize_with = "deserialize_max_tokens")]
    pub max_tokens: Option<i64>,
    /// None: as many as needed, but a subscription has a limit of its own
    #[serde(default, deserialize_with = "deserialize_max_requests")]
    pub max_requests: Option<i64>,
    #[serde(
        default = "default_junior_messages",
        deserialize_with = "deserialize_junior_messages"
    )]
    pub junior_messages: i64,
    #[serde(
        default = "default_premium_messages",
        deserialize_with = "deserialize_premium_messages"
    )]
    pub premium_messages: i64,
    #[serde(
        default = "default_max_children",
        deserialize_with = "deserialize_max_children"
    )]
    pub max_children: i64,
}

fn default_max_attempts() -> i64 {
    3
}
fn default_turn_timeout() -> i64 {
    1800
}
fn default_junior_messages() -> i64 {
    20
}
fn default_premium_messages() -> i64 {
    3
}
fn default_max_children() -> i64 {
    4
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_attempts: default_max_attempts(),
            turn_timeout: default_turn_timeout(),
            max_tokens: None,
            max_requests: None,
            junior_messages: default_junior_messages(),
            premium_messages: default_premium_messages(),
            max_children: default_max_children(),
        }
    }
}

impl Budget {
    /// Requests and tokens. What is not set is unlimited, except for a subscription.
    pub fn allowed(&self, subscription: bool) -> (f64, f64) {
        let (requests, tokens) = if subscription {
            (SUBSCRIPTION_REQUESTS as f64, SUBSCRIPTION_TOKENS as f64)
        } else {
            (f64::INFINITY, f64::INFINITY)
        };
        (
            self.max_requests.map_or(requests, |value| value as f64),
            self.max_tokens.map_or(tokens, |value| value as f64),
        )
    }
}

fn default_permitted_paths() -> Vec<RepoGlob> {
    vec!["**".to_string()]
}
fn default_task_kind() -> TaskKind {
    TaskKind::Implement
}
fn default_role() -> Role {
    Role::JuniorDeveloper
}
fn default_level_low() -> Level {
    Level::Low
}
fn default_level_medium() -> Level {
    Level::Medium
}
fn default_data_policy() -> DataPolicy {
    DataPolicy::Unset
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContract {
    #[serde(deserialize_with = "deserialize_objective")]
    pub objective: String,
    #[serde(default, deserialize_with = "deserialize_specification")]
    pub specification: String,
    #[serde(default = "default_task_kind")]
    pub kind: TaskKind,
    /// Type of the commit; None: derived from the change
    #[serde(default)]
    pub change: Option<ChangeType>,
    #[serde(default = "default_role")]
    pub role: Role,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(
        default = "default_permitted_paths",
        deserialize_with = "deserialize_globs"
    )]
    pub permitted_paths: Vec<RepoGlob>,
    /// Tests that judge this task; the worker may never change them
    #[serde(default, deserialize_with = "deserialize_globs")]
    pub acceptance_paths: Vec<RepoGlob>,
    #[serde(default)]
    pub validation: Vec<ValidationCommand>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_globs")]
    pub required_artifacts: Vec<RepoGlob>,
    #[serde(default = "default_level_low")]
    pub complexity: Level,
    #[serde(default = "default_level_medium")]
    pub risk: Level,
    #[serde(default = "default_data_policy")]
    pub data_policy: DataPolicy,
    #[serde(default)]
    pub deadline: Option<f64>,
    #[serde(default)]
    pub budget: Budget,
}

impl TaskContract {
    pub fn writes(&self) -> bool {
        matches!(
            self.kind,
            TaskKind::Implement | TaskKind::Test | TaskKind::Document
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    #[serde(deserialize_with = "deserialize_task_key")]
    pub key: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_priority")]
    pub priority: i64,
    pub contract: TaskContract,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TaskGraph {
    pub tasks: Vec<TaskSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskGraphFields {
    #[serde(deserialize_with = "deserialize_tasks")]
    tasks: Vec<TaskSpec>,
}

fn python_str_list<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    let rendered: Vec<String> = items.into_iter().map(compat::repr_str).collect();
    format!("[{}]", rendered.join(", "))
}

impl TaskGraph {
    fn validate_acyclic(&self) -> Result<(), String> {
        let mut deps: BTreeMap<&str, &[String]> = BTreeMap::new();
        for task in &self.tasks {
            deps.insert(&task.key, &task.depends_on);
        }
        if deps.len() != self.tasks.len() {
            return Err("task keys must be unique".to_string());
        }
        let missing: BTreeSet<&str> = deps
            .values()
            .flat_map(|dependencies| dependencies.iter().map(String::as_str))
            .filter(|dependency| !deps.contains_key(dependency))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "unknown dependencies: {}",
                python_str_list(missing.iter().copied())
            ));
        }
        let mut done: BTreeSet<&str> = BTreeSet::new();
        while done.len() < deps.len() {
            let ready: Vec<&str> = deps
                .iter()
                .filter(|(key, dependencies)| {
                    !done.contains(*key)
                        && dependencies
                            .iter()
                            .all(|dependency| done.contains(dependency.as_str()))
                })
                .map(|(key, _)| *key)
                .collect();
            if ready.is_empty() {
                let remaining: BTreeSet<&str> = deps
                    .keys()
                    .copied()
                    .filter(|key| !done.contains(key))
                    .collect();
                return Err(format!(
                    "circular dependency among: {}",
                    python_str_list(remaining.iter().copied())
                ));
            }
            done.extend(ready);
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for TaskGraph {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = TaskGraphFields::deserialize(deserializer)?;
        let graph = Self {
            tasks: fields.tasks,
        };
        graph.validate_acyclic().map_err(de::Error::custom)?;
        Ok(graph)
    }
}

/// Of a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    pub name: String,
    pub email: String,
}

impl fmt::Display for Author {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} <{}>", self.name, self.email)
    }
}

string_enum! {
    pub enum ReviewNeed {
        None => "none",
        Peer => "peer",
        Premium => "premium",
    }
}

fn default_review_need_premium() -> ReviewNeed {
    ReviewNeed::Premium
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Mode {
    pub low: ReviewNeed,
    pub medium: ReviewNeed,
    pub high: ReviewNeed,
    /// A senior agent explains once what to do if a junior is stuck
    pub advice: bool,
    /// Extra senior-granted attempt resets when a junior times out
    pub extensions: i64,
    /// A person accepts changes of high risk after their review
    pub accept: bool,
    /// How often senior agents write the change, after advice
    pub rescues: i64,
    /// How often a colleague starts over if no senior may help
    pub restarts: i64,
    /// How often a peer may send a change back; None: until there are no attempts left
    pub rounds: Option<i64>,
    /// If a review is impossible, the next best one counts, not a person
    pub alone: bool,
    /// An architect splits an objective into tasks if nothing else is said
    pub plan: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeFields {
    #[serde(default = "default_review_need_premium")]
    low: ReviewNeed,
    #[serde(default = "default_review_need_premium")]
    medium: ReviewNeed,
    #[serde(default = "default_review_need_premium")]
    high: ReviewNeed,
    #[serde(default = "default_true")]
    advice: bool,
    #[serde(default, deserialize_with = "deserialize_extensions")]
    extensions: i64,
    #[serde(default = "default_true")]
    accept: bool,
    #[serde(default, deserialize_with = "deserialize_rescues")]
    rescues: i64,
    #[serde(default, deserialize_with = "deserialize_restarts")]
    restarts: i64,
    #[serde(default, deserialize_with = "deserialize_rounds")]
    rounds: Option<i64>,
    #[serde(default)]
    alone: bool,
    #[serde(default)]
    plan: bool,
}

impl Default for Mode {
    fn default() -> Self {
        Self {
            low: default_review_need_premium(),
            medium: default_review_need_premium(),
            high: default_review_need_premium(),
            advice: default_true(),
            extensions: 0,
            accept: default_true(),
            rescues: 0,
            restarts: 0,
            rounds: None,
            alone: false,
            plan: false,
        }
    }
}

impl Mode {
    fn validate(&self) -> Result<(), String> {
        if self.high != ReviewNeed::Premium {
            return Err("changes of high risk need a premium review in every mode".to_string());
        }
        let position = |need: ReviewNeed| {
            ReviewNeed::ALL
                .iter()
                .position(|candidate| *candidate == need)
                .expect("known review need")
        };
        if position(self.low) > position(self.medium) {
            return Err("medium risk needs at least the review of low risk".to_string());
        }
        Ok(())
    }

    pub fn review(&self, risk: Level) -> ReviewNeed {
        match risk {
            Level::Low => self.low,
            Level::Medium => self.medium,
            Level::High => self.high,
        }
    }
}

impl<'de> Deserialize<'de> for Mode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = ModeFields::deserialize(deserializer)?;
        let mode = Self {
            low: fields.low,
            medium: fields.medium,
            high: fields.high,
            advice: fields.advice,
            extensions: fields.extensions,
            accept: fields.accept,
            rescues: fields.rescues,
            restarts: fields.restarts,
            rounds: fields.rounds,
            alone: fields.alone,
            plan: fields.plan,
        };
        mode.validate().map_err(de::Error::custom)?;
        Ok(mode)
    }
}

fn default_job_state() -> JobState {
    JobState::Active
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: String,
    pub project: String,
    pub objective: String,
    #[serde(default = "default_mode_name")]
    pub mode: String,
    pub source_repo: String,
    #[serde(default)]
    pub base_commit: String,
    #[serde(default = "default_data_policy")]
    pub data_policy: DataPolicy,
    #[serde(default)]
    pub fhnw_eligible: bool,
    /// Agents are named as authors; without it they never appear in git
    #[serde(default)]
    pub github: bool,
    /// GitHub Copilot reviews the pull request
    #[serde(default)]
    pub copilot: bool,
    /// Checked host folders shown read-only in sandboxes
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default = "default_job_state")]
    pub state: JobState,
    #[serde(default)]
    pub deadline: Option<f64>,
    pub created_at: f64,
}

fn default_mode_name() -> String {
    "balanced".to_string()
}

string_enum! {
    pub enum PullState {
        Working => "working",
        Reviewing => "reviewing",
        Judging => "judging",
        Fixing => "fixing",
        Merging => "merging",
        Person => "person",
        Merged => "merged",
        Closed => "closed",
    }
}

fn default_pull_state() -> PullState {
    PullState::Working
}

/// The pull request of a job, from the start of the job on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pull {
    pub job_id: String,
    /// owner/name
    pub repository: String,
    pub base: String,
    /// empty until something was pushed
    #[serde(default)]
    pub branch: String,
    /// the commit that was pushed last
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub number: Option<i64>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_pull_state")]
    pub state: PullState,
    #[serde(default)]
    pub note: String,
    /// in this state
    pub since: f64,
    #[serde(default)]
    pub next_look: f64,
    /// in a row
    #[serde(default)]
    pub failures: i64,
    /// that has to end before it goes on
    #[serde(default)]
    pub task_id: Option<String>,
    /// when Copilot was asked for a review, which is paid for only once
    #[serde(default)]
    pub asked: f64,
    /// of Copilot, as JSON
    #[serde(default)]
    pub review: String,
    /// the commit that a senior agent saw last
    #[serde(default)]
    pub judged: String,
    /// decisions so far
    #[serde(default)]
    pub rounds: i64,
    /// the senior agent wants to see the corrections
    #[serde(default)]
    pub again: bool,
}

string_enum! {
    pub enum MilestoneState {
        Waiting => "WAITING",
        Running => "RUNNING",
        Completed => "COMPLETED",
        Failed => "FAILED",
        Cancelled => "CANCELLED",
    }
}

fn default_milestone_state() -> MilestoneState {
    MilestoneState::Waiting
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Milestone {
    pub id: String,
    pub parent_job_id: String,
    #[serde(deserialize_with = "deserialize_task_key")]
    pub key: String,
    #[serde(deserialize_with = "deserialize_title")]
    pub title: String,
    pub specification: String,
    pub contract: TaskContract,
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub child_job_id: Option<String>,
    #[serde(default = "default_milestone_state")]
    pub state: MilestoneState,
    #[serde(default)]
    pub reason: String,
    pub created_at: f64,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub job_id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub depth: i64,
    pub contract: TaskContract,
    pub state: TaskState,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub attempts: i64,
    #[serde(default)]
    pub interruptions: i64,
    /// up to this attempt number, attempts do not count towards the budget any more
    #[serde(default)]
    pub spent_before: i64,
    #[serde(default)]
    pub not_before: f64,
    #[serde(default)]
    pub lease_owner: Option<String>,
    #[serde(default)]
    pub lease_expires: Option<f64>,
    #[serde(default)]
    pub commit: Option<String>,
    pub created_at: f64,
    pub updated_at: f64,
}

fn default_evidence() -> Evidence {
    Evidence::Inferred
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: String,
    pub job_id: String,
    pub task_id: String,
    pub thread_id: String,
    #[serde(default)]
    pub reply_to: Option<String>,
    pub sender: String,
    pub recipient: String,
    #[serde(rename = "type")]
    pub r#type: MessageType,
    pub body: String,
    #[serde(default = "default_evidence")]
    pub evidence: Evidence,
    #[serde(default)]
    pub refs: Vec<String>,
    #[serde(default)]
    pub urgent: bool,
    pub data_policy: DataPolicy,
    pub created_at: f64,
    #[serde(default)]
    pub read_at: Option<f64>,
    #[serde(default)]
    pub acked_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub id: String,
    pub job_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
    pub author: String,
    pub title: String,
    pub body: String,
    pub data_policy: DataPolicy,
    #[serde(default)]
    pub supersedes: Option<String>,
    pub created_at: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDef {
    #[serde(deserialize_with = "deserialize_agent_id")]
    pub id: String,
    pub role: Role,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    pub responsibilities: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub can_write: bool,
    #[serde(default)]
    pub elastic: bool,
    #[serde(
        default = "default_turn_timeout",
        deserialize_with = "deserialize_turn_timeout"
    )]
    pub turn_timeout: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
}

impl Add for Usage {
    type Output = Usage;

    fn add(self, other: Usage) -> Usage {
        Usage {
            requests: self.requests + other.requests,
            input_tokens: self.input_tokens + other.input_tokens,
            output_tokens: self.output_tokens + other.output_tokens,
        }
    }
}

impl Usage {
    pub fn total(&self) -> i64 {
        self.input_tokens + self.output_tokens
    }
}

/// How busy a provider is, as far as this program causes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gauge {
    pub limit: i64,
    #[serde(default)]
    pub in_flight: i64,
    #[serde(default)]
    pub waiting: i64,
    /// median tokens per second of single answers, now and with little load
    #[serde(default)]
    pub speed: Option<f64>,
    #[serde(default)]
    pub normal_speed: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnResult {
    pub outcome: Outcome,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub structured: Option<Value>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub detail: String,
    /// Known quota reset; None means unknown
    #[serde(default)]
    pub retry_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Violation {
    pub path: String,
    pub rule: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandResult {
    pub run: String,
    pub exit_code: i64,
    pub passed: bool,
    pub seconds: f64,
    pub output_tail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationReport {
    pub passed: bool,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub violations: Vec<Violation>,
    #[serde(default)]
    pub commands: Vec<CommandResult>,
    #[serde(default)]
    pub changed_paths: Vec<String>,
    #[serde(default)]
    pub needs_review: bool,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub patch_path: Option<String>,
}

impl ValidationReport {
    pub fn summary(&self, limit: Option<usize>) -> String {
        let limit = limit.unwrap_or(6000);
        let mut lines: Vec<String> = self
            .violations
            .iter()
            .map(|violation| format!("- {}: {}", violation.path, violation.rule))
            .collect();
        for command in &self.commands {
            if !command.passed {
                lines.push(format!(
                    "`{}` failed with exit code {}:\n{}",
                    command.run, command.exit_code, command.output_tail
                ));
            }
        }
        let text = if lines.is_empty() {
            "passed".to_string()
        } else {
            lines.join("\n")
        };
        let count = text.chars().count();
        if count <= limit {
            return text;
        }
        let tail = if limit == 0 {
            text.clone()
        } else {
            text.chars().skip(count - limit).collect()
        };
        format!("[... shortened ...]\n{tail}")
    }
}
