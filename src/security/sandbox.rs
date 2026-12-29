//! Python module: `security/sandbox.py`.
//!
//! Runs untrusted commands without network, home directory or credentials, and with hard resource limits.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_memory_mb")]
    pub memory_mb: i64,
    #[serde(default = "default_cpus")]
    pub cpus: f64,
    #[serde(default = "default_processes")]
    pub processes: i64,
    /// Enough for the list of all Haskell packages.
    #[serde(default = "default_file_mb")]
    pub file_mb: i64,
    #[serde(default = "default_tmp_mb")]
    pub tmp_mb: i64,
    #[serde(default = "default_output_bytes")]
    pub output_bytes: i64,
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
