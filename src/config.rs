//! Configuration: `config/default.toml`, overridden by `config/local.toml`, plus one TOML file per agent.

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::fs;
use std::marker::PhantomData;
use std::ops::Index;
use std::path::{Component, Path, PathBuf};

use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::compat;
use crate::models::{self, AgentDef, Mode, ReviewNeed};
use crate::security::packages::Registries;
use crate::security::policy::Reach;
use crate::security::sandbox::Limits;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub String);

/// An ordered string-keyed map, like Python's `dict`: insertion order is kept.
#[derive(Clone, Debug)]
pub struct OrderedMap<V> {
    entries: Vec<(String, V)>,
}

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<V> OrderedMap<V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.entries
            .iter_mut()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(name, _)| name == key)
    }

    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        if let Some((_, slot)) = self.entries.iter_mut().find(|(name, _)| *name == key) {
            return Some(std::mem::replace(slot, value));
        }
        self.entries.push((key, value));
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.entries.iter().position(|(name, _)| name == key)?;
        Some(self.entries.remove(index).1)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.entries.iter_mut().map(|(_, value)| value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut V)> {
        self.entries.iter_mut().map(|(key, value)| (&*key, value))
    }

    pub fn into_keys(self) -> impl Iterator<Item = String> {
        self.entries.into_iter().map(|(key, _)| key)
    }

    pub fn into_values(self) -> impl Iterator<Item = V> {
        self.entries.into_iter().map(|(_, value)| value)
    }
}

impl<V: PartialEq> PartialEq for OrderedMap<V> {
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .all(|(key, value)| other.get(key).is_some_and(|found| found == value))
    }
}

impl<V: Eq> Eq for OrderedMap<V> {}

impl<V> Index<&str> for OrderedMap<V> {
    type Output = V;

    fn index(&self, key: &str) -> &V {
        self.get(key).expect("key exists in ordered map")
    }
}

impl<V> Index<String> for OrderedMap<V> {
    type Output = V;

    fn index(&self, key: String) -> &V {
        self.get(&key).expect("key exists in ordered map")
    }
}

impl<V> Index<&String> for OrderedMap<V> {
    type Output = V;

    fn index(&self, key: &String) -> &V {
        self.get(key).expect("key exists in ordered map")
    }
}

impl<V, K: Into<String>> FromIterator<(K, V)> for OrderedMap<V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut map = Self::new();
        for (key, value) in iter {
            map.insert(key.into(), value);
        }
        map
    }
}

impl<V, K: Into<String>> Extend<(K, V)> for OrderedMap<V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (key, value) in iter {
            self.insert(key.into(), value);
        }
    }
}

impl<V> IntoIterator for OrderedMap<V> {
    type Item = (String, V);
    type IntoIter = std::vec::IntoIter<(String, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a, V> IntoIterator for &'a OrderedMap<V> {
    type Item = (&'a String, &'a V);
    type IntoIter = Box<dyn Iterator<Item = (&'a String, &'a V)> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

impl<V: Serialize> Serialize for OrderedMap<V> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut map = serializer.serialize_map(Some(self.entries.len()))?;
        for (key, value) in &self.entries {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for OrderedMap<V> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OrderedMapVisitor<V>(PhantomData<V>);

        impl<'de, V: Deserialize<'de>> Visitor<'de> for OrderedMapVisitor<V> {
            type Value = OrderedMap<V>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut map = OrderedMap::new();
                while let Some((key, value)) = access.next_entry::<String, V>()? {
                    map.insert(key, value);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_map(OrderedMapVisitor(PhantomData))
    }
}

fn deserialize_kind<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    match value.as_str() {
        "opencode" | "claude" | "codex" | "antigravity" | "mock" => Ok(value),
        _ => Err(de::Error::custom(
            "Input should be 'opencode', 'claude', 'codex', 'antigravity' or 'mock'",
        )),
    }
}

fn deserialize_ge_one<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = i64::deserialize(deserializer)?;
    if value < 1 {
        return Err(de::Error::custom(
            "Input should be greater than or equal to 1",
        ));
    }
    Ok(value)
}

fn deserialize_option_ge_one<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i64>, D::Error> {
    let value = Option::<i64>::deserialize(deserializer)?;
    if let Some(number) = value {
        if number < 1 {
            return Err(de::Error::custom(
                "Input should be greater than or equal to 1",
            ));
        }
    }
    Ok(value)
}

fn deserialize_builds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = i64::deserialize(deserializer)?;
    if value < 1 {
        return Err(de::Error::custom(
            "Input should be greater than or equal to 1",
        ));
    }
    if value > 32 {
        return Err(de::Error::custom(
            "Input should be less than or equal to 32",
        ));
    }
    Ok(value)
}

fn deserialize_port<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = i64::deserialize(deserializer)?;
    if value < 0 {
        return Err(de::Error::custom(
            "Input should be greater than or equal to 0",
        ));
    }
    if value > 65535 {
        return Err(de::Error::custom(
            "Input should be less than or equal to 65535",
        ));
    }
    Ok(value)
}

fn deserialize_gt_zero<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !(value > 0.0) {
        return Err(de::Error::custom("Input should be greater than 0"));
    }
    Ok(value)
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProviderConfig {
    pub kind: String,
    pub reach: Reach,
    pub enabled: bool,
    pub base_url: Option<String>,
    pub api_key_file: Option<String>,
    pub models: Vec<String>,
    /// Model that reads the pictures in documents.
    pub ocr: Option<String>,
    /// Agents at the same time; None: as needed.
    pub max_turns: Option<i64>,
    /// Turns in 24 hours; None: no limit of our own.
    pub max_per_day: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderConfigRaw {
    #[serde(deserialize_with = "deserialize_kind")]
    kind: String,
    reach: Reach,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key_file: Option<String>,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    ocr: Option<String>,
    #[serde(default, deserialize_with = "deserialize_option_ge_one")]
    max_turns: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_option_ge_one")]
    max_per_day: Option<i64>,
}

impl<'de> Deserialize<'de> for ProviderConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = ProviderConfigRaw::deserialize(deserializer)?;
        let mut config = Self {
            kind: raw.kind,
            reach: raw.reach,
            enabled: raw.enabled,
            base_url: raw.base_url,
            api_key_file: raw.api_key_file,
            models: raw.models,
            ocr: raw.ocr,
            max_turns: raw.max_turns,
            max_per_day: raw.max_per_day,
        };
        if matches!(config.kind.as_str(), "claude" | "codex" | "antigravity")
            && config.reach != Reach::External
        {
            return Err(de::Error::custom(format!(
                "{} sends everything to its provider, so its reach has to be external",
                config.kind
            )));
        }
        let has_ocr = config.ocr.as_deref().is_some_and(|value| !value.is_empty());
        let missing_url = config
            .base_url
            .as_deref()
            .is_none_or(|value| value.is_empty());
        let missing_key = config
            .api_key_file
            .as_deref()
            .is_none_or(|value| value.is_empty());
        if has_ocr && (config.reach == Reach::External || missing_url || missing_key) {
            return Err(de::Error::custom(
                "ocr needs base_url and api_key_file, and a reach that is not external",
            ));
        }
        if config.reach == Reach::External {
            if config.max_turns.is_none() {
                config.max_turns = Some(1);
            }
            if config.max_per_day.is_none() {
                config.max_per_day = Some(25);
            }
        }
        Ok(config)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Concurrency {
    /// Always allowed at once; more as long as answers stay fast.
    pub requests: i64,
    pub builds: i64,
    pub max_load_per_cpu: f64,
    pub min_free_memory_mb: i64,
    pub min_free_disk_mb: i64,
}

fn default_requests() -> i64 {
    8
}
fn default_builds() -> i64 {
    4
}
fn default_max_load_per_cpu() -> f64 {
    1.5
}
fn default_min_free_memory_mb() -> i64 {
    4096
}
fn default_min_free_disk_mb() -> i64 {
    10_240
}

impl Default for Concurrency {
    fn default() -> Self {
        Self {
            requests: default_requests(),
            builds: default_builds(),
            max_load_per_cpu: default_max_load_per_cpu(),
            min_free_memory_mb: default_min_free_memory_mb(),
            min_free_disk_mb: default_min_free_disk_mb(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConcurrencyRaw {
    #[serde(default = "default_requests", deserialize_with = "deserialize_ge_one")]
    requests: i64,
    #[serde(default = "default_builds", deserialize_with = "deserialize_builds")]
    builds: i64,
    #[serde(
        default = "default_max_load_per_cpu",
        deserialize_with = "deserialize_gt_zero"
    )]
    max_load_per_cpu: f64,
    #[serde(default = "default_min_free_memory_mb")]
    min_free_memory_mb: i64,
    #[serde(default = "default_min_free_disk_mb")]
    min_free_disk_mb: i64,
}

impl<'de> Deserialize<'de> for Concurrency {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = ConcurrencyRaw::deserialize(deserializer)?;
        Ok(Self {
            requests: raw.requests,
            builds: raw.builds,
            max_load_per_cpu: raw.max_load_per_cpu,
            min_free_memory_mb: raw.min_free_memory_mb,
            min_free_disk_mb: raw.min_free_disk_mb,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    #[serde(default = "default_lease")]
    pub lease: f64,
    #[serde(default = "default_heartbeat")]
    pub heartbeat: f64,
    #[serde(default = "default_tick")]
    pub tick: f64,
    #[serde(default = "default_premium_batch_window")]
    pub premium_batch_window: f64,
    #[serde(default = "default_premium_batch_size")]
    pub premium_batch_size: i64,
    #[serde(default = "default_message_wait")]
    pub message_wait: f64,
}

fn default_lease() -> f64 {
    90.0
}
fn default_heartbeat() -> f64 {
    20.0
}
fn default_tick() -> f64 {
    5.0
}
fn default_premium_batch_window() -> f64 {
    600.0
}
fn default_premium_batch_size() -> i64 {
    5
}
fn default_message_wait() -> f64 {
    3600.0
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            lease: default_lease(),
            heartbeat: default_heartbeat(),
            tick: default_tick(),
            premium_batch_window: default_premium_batch_window(),
            premium_batch_size: default_premium_batch_size(),
            message_wait: default_message_wait(),
        }
    }
}

/// All agents by id. Agents of a provider without a fixed number of turns can be multiplied: `ben-2`, `ben-3` and
/// so on are copies of `ben`. Copies are found by their name alone, so nothing about them has to be stored; going
/// through all agents yields only the configured ones.
#[derive(Clone, Debug, PartialEq)]
pub struct Staff {
    agents: OrderedMap<AgentDef>,
    unlimited: HashSet<String>,
}

fn valid_copy_number(number: &str) -> bool {
    let bytes = number.as_bytes();
    if bytes.len() == 1 {
        return (b'2'..=b'9').contains(&bytes[0]);
    }
    (2..=6).contains(&bytes.len())
        && (b'1'..=b'9').contains(&bytes[0])
        && bytes[1..].iter().all(u8::is_ascii_digit)
}

impl Staff {
    pub fn new<I, S>(agents: OrderedMap<AgentDef>, unlimited: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            agents,
            unlimited: unlimited
                .into_iter()
                .map(|provider| provider.as_ref().to_string())
                .collect(),
        }
    }

    pub fn get(&self, agent_id: &str) -> Option<AgentDef> {
        if let Some(found) = self.agents.get(agent_id) {
            return Some(found.clone());
        }
        let (name, number) = match agent_id.rsplit_once('-') {
            Some((name, number)) => (name, number),
            None => ("", agent_id),
        };
        let original = self.agents.get(name)?;
        if self.unlimited.contains(&original.provider) && valid_copy_number(number) {
            let mut copy = original.clone();
            copy.id = agent_id.to_string();
            copy.elastic = true;
            return Some(copy);
        }
        None
    }

    pub fn contains(&self, agent_id: &str) -> bool {
        self.get(agent_id).is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.agents.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &AgentDef> {
        self.agents.values()
    }

    pub fn len(&self) -> usize {
        self.agents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }

    /// The configured agent itself or the one of which it is a copy, if there still is one.
    pub fn original(&self, agent_id: &str) -> Option<&AgentDef> {
        let key = if self.agents.contains_key(agent_id) {
            agent_id
        } else {
            agent_id.rsplit_once('-').map_or("", |(name, _)| name)
        };
        self.agents.get(key)
    }

    /// The first copy that has nothing to do, or None if this agent cannot be multiplied.
    pub fn copy_of<I, S>(&self, agent: &AgentDef, busy: I) -> Option<AgentDef>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        if !self.unlimited.contains(&agent.provider) {
            return None;
        }
        let busy: HashSet<String> = busy
            .into_iter()
            .map(|value| value.as_ref().to_string())
            .collect();
        let mut number: u64 = 2;
        loop {
            let name = format!("{}-{number}", agent.id);
            if !busy.contains(&name) {
                return Some(
                    self.get(&name)
                        .expect("a copy id within the numbered range is valid"),
                );
            }
            number += 1;
        }
    }
}

impl<'a> IntoIterator for &'a Staff {
    type Item = &'a String;
    type IntoIter = Box<dyn Iterator<Item = &'a String> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.agents.keys())
    }
}

impl IntoIterator for Staff {
    type Item = String;
    type IntoIter = std::vec::IntoIter<String>;

    fn into_iter(self) -> Self::IntoIter {
        self.agents.into_keys().collect::<Vec<_>>().into_iter()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Computer {
    /// While agents work, if it runs on mains power.
    pub keep_awake: bool,
    /// Clones of jobs that are over and whose result is safe.
    pub keep_days: f64,
}

fn default_computer_keep_awake() -> bool {
    false
}
fn default_keep_days() -> f64 {
    14.0
}

impl Default for Computer {
    fn default() -> Self {
        Self {
            keep_awake: default_computer_keep_awake(),
            keep_days: default_keep_days(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComputerRaw {
    #[serde(default = "default_computer_keep_awake")]
    keep_awake: bool,
    #[serde(default = "default_keep_days", deserialize_with = "deserialize_gt_zero")]
    keep_days: f64,
}

impl<'de> Deserialize<'de> for Computer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = ComputerRaw::deserialize(deserializer)?;
        Ok(Self {
            keep_awake: raw.keep_awake,
            keep_days: raw.keep_days,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Web {
    pub port: i64,
}

fn default_port() -> i64 {
    8765
}

impl Default for Web {
    fn default() -> Self {
        Self {
            port: default_port(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebRaw {
    #[serde(default = "default_port", deserialize_with = "deserialize_port")]
    port: i64,
}

impl<'de> Deserialize<'de> for Web {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = WebRaw::deserialize(deserializer)?;
        Ok(Self { port: raw.port })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHub {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub copilot: bool,
    /// None: what is set in your account on GitHub.
    #[serde(default = "default_review_effort")]
    pub review_effort: Option<String>,
    /// Seconds.
    #[serde(default = "default_look_every")]
    pub look_every: f64,
    #[serde(default = "default_wait_for_copilot")]
    pub wait_for_copilot: f64,
    #[serde(default = "default_wait_for_checks")]
    pub wait_for_checks: f64,
    /// Until then, no checks can also mean: not yet.
    #[serde(default = "default_checks_appear_within")]
    pub checks_appear_within: f64,
}

fn default_review_effort() -> Option<String> {
    Some("lite".to_string())
}
fn default_look_every() -> f64 {
    30.0
}
fn default_wait_for_copilot() -> f64 {
    1200.0
}
fn default_wait_for_checks() -> f64 {
    3600.0
}
fn default_checks_appear_within() -> f64 {
    60.0
}

impl Default for GitHub {
    fn default() -> Self {
        Self {
            enabled: false,
            copilot: false,
            review_effort: default_review_effort(),
            look_every: default_look_every(),
            wait_for_copilot: default_wait_for_copilot(),
            wait_for_checks: default_wait_for_checks(),
            checks_appear_within: default_checks_appear_within(),
        }
    }
}

pub const BALANCED: Mode = Mode {
    low: ReviewNeed::None,
    medium: ReviewNeed::Peer,
    high: ReviewNeed::Premium,
    advice: true,
    accept: false,
    rescues: 0,
    restarts: 0,
    rounds: None,
    alone: false,
    plan: false,
};

fn default_mode() -> String {
    "balanced".to_string()
}

fn default_modes() -> OrderedMap<Mode> {
    let mut modes = OrderedMap::new();
    modes.insert("balanced".to_string(), BALANCED);
    modes
}

fn default_slice() -> String {
    "aicouncil.slice".to_string()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settings {
    pub root: PathBuf,
    pub concurrency: Concurrency,
    pub timing: Timing,
    pub sandbox: Limits,
    pub computer: Computer,
    pub web: Web,
    pub github: GitHub,
    pub packages: Registries,
    /// Of jobs that do not say another one.
    pub mode: String,
    pub modes: OrderedMap<Mode>,
    /// The owner gives the office only what the terms of Planet Express allow.
    pub fhnw_allowed: bool,
    pub slice: String,
    pub providers: OrderedMap<ProviderConfig>,
    pub agents: OrderedMap<AgentDef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsRaw {
    root: PathBuf,
    #[serde(default)]
    concurrency: Concurrency,
    #[serde(default)]
    timing: Timing,
    #[serde(default)]
    sandbox: Limits,
    #[serde(default)]
    computer: Computer,
    #[serde(default)]
    web: Web,
    #[serde(default)]
    github: GitHub,
    #[serde(default)]
    packages: Registries,
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default = "default_modes")]
    modes: OrderedMap<Mode>,
    #[serde(default)]
    fhnw_allowed: bool,
    #[serde(default = "default_slice")]
    slice: String,
    providers: OrderedMap<ProviderConfig>,
    agents: OrderedMap<AgentDef>,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = SettingsRaw::deserialize(deserializer)?;
        let settings = Self {
            root: raw.root,
            concurrency: raw.concurrency,
            timing: raw.timing,
            sandbox: raw.sandbox,
            computer: raw.computer,
            web: raw.web,
            github: raw.github,
            packages: raw.packages,
            mode: raw.mode,
            modes: raw.modes,
            fhnw_allowed: raw.fhnw_allowed,
            slice: raw.slice,
            providers: raw.providers,
            agents: raw.agents,
        };
        if !settings.modes.contains_key(&settings.mode) {
            let names = settings
                .modes
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Err(de::Error::custom(format!(
                "mode {} is not one of {names}",
                compat::repr_str(&settings.mode)
            )));
        }
        Ok(settings)
    }
}

impl Settings {
    /// Everything that nobody but the office may see: database, logins, keys.
    pub fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    pub fn database(&self) -> PathBuf {
        self.root.join("state").join("council.db")
    }

    pub fn run_dir(&self) -> PathBuf {
        self.root.join("state").join("run")
    }

    pub fn downloads(&self) -> PathBuf {
        self.root.join("state").join("packages")
    }

    pub fn homes(&self) -> PathBuf {
        self.root.join("state").join("homes")
    }

    /// The office's own login at a premium provider, apart from the one of the person.
    pub fn login(&self, program: &str) -> PathBuf {
        self.root.join("state").join("logins").join(program)
    }

    pub fn worktrees(&self) -> PathBuf {
        self.root.join(".worktrees")
    }

    pub fn artifacts(&self) -> PathBuf {
        self.root.join("artifacts")
    }

    /// Bundled skills that every spawned agent can see and load when appropriate.
    pub fn skills(&self) -> PathBuf {
        self.root.join("skills")
    }

    /// The documents of a job as text files, if it has any. Only agents that run in our sandbox see them.
    pub fn documents(&self, job_id: &str) -> PathBuf {
        self.artifacts().join(job_id).join("documents")
    }

    pub fn reach(&self, agent_id: &str) -> Reach {
        let staff = self.staff();
        let agent = staff.get(agent_id).unwrap_or_else(|| {
            panic!("KeyError: {}", compat::repr_str(agent_id))
        });
        self.providers
            .get(&agent.provider)
            .unwrap_or_else(|| panic!("KeyError: {}", compat::repr_str(&agent.provider)))
            .reach
    }

    pub fn staff(&self) -> Staff {
        let unlimited = self
            .providers
            .iter()
            .filter(|(_, provider)| provider.max_turns.is_none())
            .map(|(name, _)| name.clone())
            .collect::<HashSet<_>>();
        Staff::new(self.agents.clone(), unlimited)
    }
}

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

fn expanduser(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if text == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = text.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    } else if let Some(rest) = text.strip_prefix('~') {
        let (name, tail) = match rest.split_once('/') {
            Some((name, tail)) => (name, Some(tail)),
            None => (rest, None),
        };
        if !name.is_empty() {
            if let Ok(Some(user)) = nix::unistd::User::from_name(name) {
                return match tail {
                    Some(tail) => user.dir.join(tail),
                    None => user.dir,
                };
            }
        }
    }
    path.to_path_buf()
}

fn resolve_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(found) = fs::canonicalize(&absolute) {
        return found;
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                match fs::canonicalize(&candidate) {
                    Ok(found) => resolved = found,
                    Err(_) => resolved.push(part),
                }
            }
        }
    }
    if resolved.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        resolved
    }
}

pub fn project_root() -> PathBuf {
    if let Some(custom) = env::var_os("AI_COUNCIL_ROOT") {
        if !custom.is_empty() {
            return resolve_path(&expanduser(Path::new(&custom)));
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn merge(base: Map<String, Value>, extra: Map<String, Value>) -> Map<String, Value> {
    let mut out = base;
    for (key, value) in extra {
        let merged = match (out.get(&key), &value) {
            (Some(Value::Object(existing)), Value::Object(added)) => {
                Value::Object(merge(existing.clone(), added.clone()))
            }
            _ => value,
        };
        out.insert(key, merged);
    }
    out
}

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

pub fn load(root: Option<&Path>) -> Result<Settings, ConfigError> {
    let root = root
        .map(Path::to_path_buf)
        .unwrap_or_else(project_root);
    let loaded = (|| -> Result<Settings, String> {
        let default_path = root.join("config").join("default.toml");
        let default_text = read_text(&default_path)?;
        let values = toml::from_str::<Value>(&default_text).map_err(|error| error.to_string())?;
        let mut map = match values {
            Value::Object(map) => map,
            other => {
                return Err(format!("expected a table, got {other}"));
            }
        };
        let local_path = root.join("config").join("local.toml");
        if local_path.exists() {
            let local_text = read_text(&local_path)?;
            let local = toml::from_str::<Value>(&local_text).map_err(|error| error.to_string())?;
            if let Value::Object(local_map) = local {
                map = merge(map, local_map);
            } else {
                return Err("expected a table in local.toml".to_string());
            }
        }
        for reserved in ["root", "agents"] {
            if map.contains_key(reserved) {
                return Err(format!(
                    "Settings() got multiple values for keyword argument '{reserved}'"
                ));
            }
        }

        let agents_dir = root.join("agents");
        let mut paths: Vec<PathBuf> = match fs::read_dir(&agents_dir) {
            Ok(entries) => entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".toml"))
                })
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(format!("{}: {error}", agents_dir.display())),
        };
        paths.sort();
        let mut agents = Map::new();
        for path in paths {
            let text = read_text(&path)?;
            let value = toml::from_str::<Value>(&text).map_err(|error| error.to_string())?;
            let Value::Object(mut object) = value else {
                return Err(format!("expected a table in {}", path.display()));
            };
            if object.contains_key("id") {
                return Err(format!(
                    "AgentDef() got multiple values for keyword argument 'id' in {}",
                    path.display()
                ));
            }
            let id = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            object.insert("id".to_string(), Value::String(id));
            let agent: AgentDef =
                models::parse(Value::Object(object)).map_err(|error| error.to_string())?;
            let value = serde_json::to_value(&agent).map_err(|error| error.to_string())?;
            agents.insert(agent.id.clone(), value);
        }

        map.insert(
            "root".to_string(),
            Value::String(root.to_string_lossy().into_owned()),
        );
        map.insert("agents".to_string(), Value::Object(agents));
        models::parse(Value::Object(map)).map_err(|error| error.to_string())
    })();
    let settings = match loaded {
        Ok(settings) => settings,
        Err(message) => {
            return Err(ConfigError(format!(
                "configuration in {}: {message}",
                root.display()
            )));
        }
    };
    for agent in settings.agents.values() {
        let Some(provider) = settings.providers.get(&agent.provider) else {
            return Err(ConfigError(format!(
                "agent {}: unknown provider {}",
                agent.id, agent.provider
            )));
        };
        if !provider.models.is_empty() && !provider.models.contains(&agent.model) {
            return Err(ConfigError(format!(
                "agent {}: model {} is not listed for {}",
                agent.id, agent.model, agent.provider
            )));
        }
    }
    Ok(settings)
}
