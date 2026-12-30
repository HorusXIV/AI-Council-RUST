//! Python module: `security/packages.py`.
//!
//! The second way out of a sandbox: downloads from the official registries of packages, and nothing else.

use serde::de::Deserializer;
use serde::{Deserialize, Serialize};

use crate::config::{deserialize_bool, deserialize_string_list, deserialize_table};

/// From where agents and checks may download dependencies. Nothing else of the internet can be reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Registries {
    pub enabled: bool,
    pub hosts: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistriesRaw {
    #[serde(default, deserialize_with = "deserialize_bool")]
    enabled: bool,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    hosts: Vec<String>,
}

impl<'de> Deserialize<'de> for Registries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: RegistriesRaw = deserialize_table(deserializer, "Registries")?;
        Ok(Self {
            enabled: raw.enabled,
            hosts: raw.hosts,
        })
    }
}

impl Default for Registries {
    fn default() -> Self {
        Self {
            enabled: false,
            hosts: Vec::new(),
        }
    }
}
