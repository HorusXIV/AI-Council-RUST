//! Python module: `security/sandbox.py`.
//!
//! Runs untrusted commands without network, home directory or credentials, and with hard resource limits.

use serde::de::Deserializer;
use serde::{Deserialize, Serialize};

use crate::config::{deserialize_float, deserialize_int, deserialize_table};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Limits {
    pub memory_mb: i64,
    pub cpus: f64,
    pub processes: i64,
    /// Enough for the list of all Haskell packages.
    pub file_mb: i64,
    pub tmp_mb: i64,
    pub output_bytes: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsRaw {
    #[serde(default = "default_memory_mb", deserialize_with = "deserialize_int")]
    memory_mb: i64,
    #[serde(default = "default_cpus", deserialize_with = "deserialize_float")]
    cpus: f64,
    #[serde(default = "default_processes", deserialize_with = "deserialize_int")]
    processes: i64,
    #[serde(default = "default_file_mb", deserialize_with = "deserialize_int")]
    file_mb: i64,
    #[serde(default = "default_tmp_mb", deserialize_with = "deserialize_int")]
    tmp_mb: i64,
    #[serde(default = "default_output_bytes", deserialize_with = "deserialize_int")]
    output_bytes: i64,
}

impl<'de> Deserialize<'de> for Limits {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: LimitsRaw = deserialize_table(deserializer, "Limits")?;
        Ok(Self {
            memory_mb: raw.memory_mb,
            cpus: raw.cpus,
            processes: raw.processes,
            file_mb: raw.file_mb,
            tmp_mb: raw.tmp_mb,
            output_bytes: raw.output_bytes,
        })
    }
}

fn default_memory_mb() -> i64 {
    4096
}
fn default_cpus() -> f64 {
    2.0
}
fn default_processes() -> i64 {
    512
}
fn default_file_mb() -> i64 {
    1536
}
fn default_tmp_mb() -> i64 {
    1024
}
fn default_output_bytes() -> i64 {
    4_000_000
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_mb: default_memory_mb(),
            cpus: default_cpus(),
            processes: default_processes(),
            file_mb: default_file_mb(),
            tmp_mb: default_tmp_mb(),
            output_bytes: default_output_bytes(),
        }
    }
}
