//! Python package: `ai_council/__init__.py`.

use std::path::PathBuf;

pub mod adapters;
pub mod benchmark;
pub mod cli;
pub mod compat;
pub mod config;
pub mod control;
pub mod conventions;
pub mod db;
pub mod direct;
pub mod documents;
pub mod github;
pub mod mailbox;
pub mod metrics;
pub mod models;
pub mod orchestrator;
pub mod outline;
pub mod references;
pub mod remote;
pub mod report;
pub mod security;
pub mod settings_io;
pub mod skills;
pub mod validation;
pub mod web;
pub mod workspace;

/// The folder holding the non-Rust files of the Python package: web/static, sandbox_files,
/// security/ignored.txt and sandbox scripts.
pub fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join("ai_council")
}
