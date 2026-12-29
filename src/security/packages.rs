//! Python module: `security/packages.py`.
//!
//! The second way out of a sandbox: downloads from the official registries of packages, and nothing else.

use serde::{Deserialize, Serialize};

/// From where agents and checks may download dependencies. Nothing else of the internet can be reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registries {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub hosts: Vec<String>,
}

impl Default for Registries {
    fn default() -> Self {
        Self {
            enabled: false,
            hosts: Vec::new(),
        }
    }
}
