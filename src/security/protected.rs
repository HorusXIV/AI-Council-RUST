//! Python module: `security/protected.py`.
//!
//! Deterministic checks of what a worker changed. Works on git's own view of the change, not on reports.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::compat;
use crate::models::TaskContract;
pub use crate::models::Violation;
use crate::package_dir;

pub const SECRET_FILES: &[&str] = &[
    "**/.env",
    "**/.env.*",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/id_rsa*",
    "**/id_ed25519*",
    "**/.netrc",
    "**/.npmrc",
    "**/.pypirc",
    "**/credentials",
    "**/credentials.*",
    "**/.git-credentials",
];

/// Files that steer agents, run by themselves on somebody's machine, or define policy. Never writable by a task.
pub const PROTECTED: &[&str] = &[
    "**/AGENTS.md",
    "**/AGENTS.override.md",
    "**/CLAUDE.md",
    "**/CLAUDE.local.md",
    "**/GEMINI.md",
    "**/.claude/**",
    "**/.codex/**",
    "**/.gemini/**",
    "**/.opencode/**",
    "**/.agents/**",
    "**/.antigravity/**",
    "**/.cursor/**",
    "**/.cursorrules",
    "**/opencode.json",
    "**/opencode.jsonc",
    "**/.mcp.json",
    "**/.github/**",
    "**/.gitlab-ci.yml",
    "**/.gitlab/**",
    "**/Jenkinsfile",
    "**/.circleci/**",
    "**/.gitmodules",
    "**/.gitattributes",
    "**/.git",
    "**/.git/**",
    "**/.husky/**",
    "**/.pre-commit-config.yaml",
    "**/.envrc",
    "**/.vscode/**",
    "**/.idea/**",
    "**/SECURITY.md",
    "**/CODEOWNERS",
];

/// Files that decide how tests run. Allowed only when the contract names the exact file, and then always reviewed.
pub const TEST_TOOLING: &[&str] = &[
    "**/conftest.py",
    "**/pytest.ini",
    "**/tox.ini",
    "**/noxfile.py",
    "**/setup.cfg",
    "**/pyproject.toml",
    "**/sitecustomize.py",
    "**/usercustomize.py",
    "**/*.pth",
    "**/Makefile",
    "**/justfile",
    "**/package.json",
    "**/jest.config.*",
    "**/vitest.config.*",
    "**/build.rs",
    "**/.cargo/**",
    "**/build.gradle*",
    "**/pom.xml",
];

/// What a project gets from others. Somebody else always looks at a change of these.
pub const DEPENDENCIES: &[&str] = &[
    "**/Cargo.toml",
    "**/Cargo.lock",
    "**/requirements*.txt",
    "**/uv.lock",
    "**/poetry.lock",
    "**/*.cabal",
    "**/cabal.project*",
    "**/package-lock.json",
    "**/go.mod",
    "**/go.sum",
    "**/*.gradle.lockfile",
];

pub static LOCKS: LazyLock<BTreeMap<&'static str, &'static str>> = LazyLock::new(|| {
    BTreeMap::from([
        ("Cargo.lock", "Cargo.toml"),
        ("uv.lock", "pyproject.toml"),
        ("poetry.lock", "pyproject.toml"),
        ("package-lock.json", "package.json"),
        ("cabal.project.freeze", "cabal.project"),
        ("gradle.lockfile", "build.gradle"),
    ])
});

/// Caches and installed packages, see ignored.txt.
pub static CACHES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let path = package_dir().join("security").join("ignored.txt");
    let text = fs::read_to_string(path).expect("read ignored.txt");
    compat::splitlines(&text)
        .into_iter()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            if line.ends_with('/') {
                format!("**/{line}**")
            } else {
                format!("**/{line}")
            }
        })
        .collect()
});

pub const MAX_CHANGED_FILES: usize = 500;
pub const MAX_FILE_SIZE: i64 = 5_000_000;
pub const SYMLINK: &str = "120000";
pub const GITLINK: &str = "160000";
pub const NOTHING: &str = "000000";

// Keys with a form that is hardly ever used for anything else.
const BEGIN: &str = "-----BEGIN [A-Z ]*PRIVATE KEY-----";
const END: &str = "-----END [A-Z ]*PRIVATE KEY-----";
pub const REMOVED: &str = "[key removed]";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub path: String,
    pub status: String,
    pub old_mode: String,
    pub new_mode: String,
    #[serde(default)]
    pub link_target: Option<String>,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub old_blob: String,
    #[serde(default)]
    pub new_blob: String,
}

fn casefold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if let Some(mapped) = casefold_override(ch as u32) {
            out.push_str(mapped);
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

fn casefold_override(code: u32) -> Option<&'static str> {
    CASEFOLD_OVERRIDES
        .binary_search_by_key(&code, |&(key, _)| key)
        .ok()
        .map(|index| CASEFOLD_OVERRIDES[index].1)
}

// Characters where Python's `str.casefold()` differs from Rust's `char::to_lowercase()`.
static CASEFOLD_OVERRIDES: &[(u32, &str)] = &[
    (0xb5, "\u{3bc}"),
    (0xdf, "\u{73}\u{73}"),
    (0x149, "\u{2bc}\u{6e}"),
    (0x17f, "\u{73}"),
    (0x1f0, "\u{6a}\u{30c}"),
    (0x345, "\u{3b9}"),
    (0x390, "\u{3b9}\u{308}\u{301}"),
    (0x3b0, "\u{3c5}\u{308}\u{301}"),
    (0x3c2, "\u{3c3}"),
    (0x3d0, "\u{3b2}"),
    (0x3d1, "\u{3b8}"),
    (0x3d5, "\u{3c6}"),
    (0x3d6, "\u{3c0}"),
    (0x3f0, "\u{3ba}"),
    (0x3f1, "\u{3c1}"),
    (0x3f5, "\u{3b5}"),
    (0x587, "\u{565}\u{582}"),
    (0x13a0, "\u{13a0}"),
    (0x13a1, "\u{13a1}"),
    (0x13a2, "\u{13a2}"),
    (0x13a3, "\u{13a3}"),
    (0x13a4, "\u{13a4}"),
    (0x13a5, "\u{13a5}"),
    (0x13a6, "\u{13a6}"),
    (0x13a7, "\u{13a7}"),
    (0x13a8, "\u{13a8}"),
    (0x13a9, "\u{13a9}"),
    (0x13aa, "\u{13aa}"),
    (0x13ab, "\u{13ab}"),
    (0x13ac, "\u{13ac}"),
    (0x13ad, "\u{13ad}"),
    (0x13ae, "\u{13ae}"),
    (0x13af, "\u{13af}"),
    (0x13b0, "\u{13b0}"),
    (0x13b1, "\u{13b1}"),
    (0x13b2, "\u{13b2}"),
    (0x13b3, "\u{13b3}"),
    (0x13b4, "\u{13b4}"),
    (0x13b5, "\u{13b5}"),
    (0x13b6, "\u{13b6}"),
    (0x13b7, "\u{13b7}"),
    (0x13b8, "\u{13b8}"),
    (0x13b9, "\u{13b9}"),
    (0x13ba, "\u{13ba}"),
    (0x13bb, "\u{13bb}"),
    (0x13bc, "\u{13bc}"),
    (0x13bd, "\u{13bd}"),
    (0x13be, "\u{13be}"),
    (0x13bf, "\u{13bf}"),
    (0x13c0, "\u{13c0}"),
    (0x13c1, "\u{13c1}"),
    (0x13c2, "\u{13c2}"),
    (0x13c3, "\u{13c3}"),
    (0x13c4, "\u{13c4}"),
    (0x13c5, "\u{13c5}"),
    (0x13c6, "\u{13c6}"),
    (0x13c7, "\u{13c7}"),
    (0x13c8, "\u{13c8}"),
    (0x13c9, "\u{13c9}"),
    (0x13ca, "\u{13ca}"),
    (0x13cb, "\u{13cb}"),
    (0x13cc, "\u{13cc}"),
    (0x13cd, "\u{13cd}"),
    (0x13ce, "\u{13ce}"),
    (0x13cf, "\u{13cf}"),
    (0x13d0, "\u{13d0}"),
    (0x13d1, "\u{13d1}"),
    (0x13d2, "\u{13d2}"),
    (0x13d3, "\u{13d3}"),
    (0x13d4, "\u{13d4}"),
    (0x13d5, "\u{13d5}"),
    (0x13d6, "\u{13d6}"),
    (0x13d7, "\u{13d7}"),
    (0x13d8, "\u{13d8}"),
    (0x13d9, "\u{13d9}"),
    (0x13da, "\u{13da}"),
    (0x13db, "\u{13db}"),
    (0x13dc, "\u{13dc}"),
    (0x13dd, "\u{13dd}"),
    (0x13de, "\u{13de}"),
    (0x13df, "\u{13df}"),
    (0x13e0, "\u{13e0}"),
    (0x13e1, "\u{13e1}"),
    (0x13e2, "\u{13e2}"),
    (0x13e3, "\u{13e3}"),
    (0x13e4, "\u{13e4}"),
    (0x13e5, "\u{13e5}"),
    (0x13e6, "\u{13e6}"),
    (0x13e7, "\u{13e7}"),
    (0x13e8, "\u{13e8}"),
    (0x13e9, "\u{13e9}"),
    (0x13ea, "\u{13ea}"),
    (0x13eb, "\u{13eb}"),
    (0x13ec, "\u{13ec}"),
    (0x13ed, "\u{13ed}"),
    (0x13ee, "\u{13ee}"),
    (0x13ef, "\u{13ef}"),
    (0x13f0, "\u{13f0}"),
    (0x13f1, "\u{13f1}"),
    (0x13f2, "\u{13f2}"),
    (0x13f3, "\u{13f3}"),
    (0x13f4, "\u{13f4}"),
    (0x13f5, "\u{13f5}"),
    (0x13f8, "\u{13f0}"),
    (0x13f9, "\u{13f1}"),
    (0x13fa, "\u{13f2}"),
    (0x13fb, "\u{13f3}"),
    (0x13fc, "\u{13f4}"),
    (0x13fd, "\u{13f5}"),
    (0x1c80, "\u{432}"),
    (0x1c81, "\u{434}"),
    (0x1c82, "\u{43e}"),
    (0x1c83, "\u{441}"),
    (0x1c84, "\u{442}"),
    (0x1c85, "\u{442}"),
    (0x1c86, "\u{44a}"),
    (0x1c87, "\u{463}"),
    (0x1c88, "\u{a64b}"),
    (0x1e96, "\u{68}\u{331}"),
    (0x1e97, "\u{74}\u{308}"),
    (0x1e98, "\u{77}\u{30a}"),
    (0x1e99, "\u{79}\u{30a}"),
    (0x1e9a, "\u{61}\u{2be}"),
    (0x1e9b, "\u{1e61}"),
    (0x1e9e, "\u{73}\u{73}"),
    (0x1f50, "\u{3c5}\u{313}"),
    (0x1f52, "\u{3c5}\u{313}\u{300}"),
    (0x1f54, "\u{3c5}\u{313}\u{301}"),
    (0x1f56, "\u{3c5}\u{313}\u{342}"),
    (0x1f80, "\u{1f00}\u{3b9}"),
    (0x1f81, "\u{1f01}\u{3b9}"),
    (0x1f82, "\u{1f02}\u{3b9}"),
    (0x1f83, "\u{1f03}\u{3b9}"),
    (0x1f84, "\u{1f04}\u{3b9}"),
    (0x1f85, "\u{1f05}\u{3b9}"),
    (0x1f86, "\u{1f06}\u{3b9}"),
    (0x1f87, "\u{1f07}\u{3b9}"),
    (0x1f88, "\u{1f00}\u{3b9}"),
    (0x1f89, "\u{1f01}\u{3b9}"),
    (0x1f8a, "\u{1f02}\u{3b9}"),
    (0x1f8b, "\u{1f03}\u{3b9}"),
    (0x1f8c, "\u{1f04}\u{3b9}"),
    (0x1f8d, "\u{1f05}\u{3b9}"),
    (0x1f8e, "\u{1f06}\u{3b9}"),
    (0x1f8f, "\u{1f07}\u{3b9}"),
    (0x1f90, "\u{1f20}\u{3b9}"),
    (0x1f91, "\u{1f21}\u{3b9}"),
    (0x1f92, "\u{1f22}\u{3b9}"),
    (0x1f93, "\u{1f23}\u{3b9}"),
    (0x1f94, "\u{1f24}\u{3b9}"),
    (0x1f95, "\u{1f25}\u{3b9}"),
    (0x1f96, "\u{1f26}\u{3b9}"),
    (0x1f97, "\u{1f27}\u{3b9}"),
    (0x1f98, "\u{1f20}\u{3b9}"),
    (0x1f99, "\u{1f21}\u{3b9}"),
    (0x1f9a, "\u{1f22}\u{3b9}"),
    (0x1f9b, "\u{1f23}\u{3b9}"),
    (0x1f9c, "\u{1f24}\u{3b9}"),
    (0x1f9d, "\u{1f25}\u{3b9}"),
    (0x1f9e, "\u{1f26}\u{3b9}"),
    (0x1f9f, "\u{1f27}\u{3b9}"),
    (0x1fa0, "\u{1f60}\u{3b9}"),
    (0x1fa1, "\u{1f61}\u{3b9}"),
    (0x1fa2, "\u{1f62}\u{3b9}"),
    (0x1fa3, "\u{1f63}\u{3b9}"),
    (0x1fa4, "\u{1f64}\u{3b9}"),
    (0x1fa5, "\u{1f65}\u{3b9}"),
    (0x1fa6, "\u{1f66}\u{3b9}"),
    (0x1fa7, "\u{1f67}\u{3b9}"),
    (0x1fa8, "\u{1f60}\u{3b9}"),
    (0x1fa9, "\u{1f61}\u{3b9}"),
    (0x1faa, "\u{1f62}\u{3b9}"),
    (0x1fab, "\u{1f63}\u{3b9}"),
    (0x1fac, "\u{1f64}\u{3b9}"),
    (0x1fad, "\u{1f65}\u{3b9}"),
    (0x1fae, "\u{1f66}\u{3b9}"),
    (0x1faf, "\u{1f67}\u{3b9}"),
    (0x1fb2, "\u{1f70}\u{3b9}"),
    (0x1fb3, "\u{3b1}\u{3b9}"),
    (0x1fb4, "\u{3ac}\u{3b9}"),
    (0x1fb6, "\u{3b1}\u{342}"),
    (0x1fb7, "\u{3b1}\u{342}\u{3b9}"),
    (0x1fbc, "\u{3b1}\u{3b9}"),
    (0x1fbe, "\u{3b9}"),
    (0x1fc2, "\u{1f74}\u{3b9}"),
    (0x1fc3, "\u{3b7}\u{3b9}"),
    (0x1fc4, "\u{3ae}\u{3b9}"),
    (0x1fc6, "\u{3b7}\u{342}"),
    (0x1fc7, "\u{3b7}\u{342}\u{3b9}"),
    (0x1fcc, "\u{3b7}\u{3b9}"),
    (0x1fd2, "\u{3b9}\u{308}\u{300}"),
    (0x1fd3, "\u{3b9}\u{308}\u{301}"),
    (0x1fd6, "\u{3b9}\u{342}"),
    (0x1fd7, "\u{3b9}\u{308}\u{342}"),
    (0x1fe2, "\u{3c5}\u{308}\u{300}"),
    (0x1fe3, "\u{3c5}\u{308}\u{301}"),
    (0x1fe4, "\u{3c1}\u{313}"),
    (0x1fe6, "\u{3c5}\u{342}"),
    (0x1fe7, "\u{3c5}\u{308}\u{342}"),
    (0x1ff2, "\u{1f7c}\u{3b9}"),
    (0x1ff3, "\u{3c9}\u{3b9}"),
    (0x1ff4, "\u{3ce}\u{3b9}"),
    (0x1ff6, "\u{3c9}\u{342}"),
    (0x1ff7, "\u{3c9}\u{342}\u{3b9}"),
    (0x1ffc, "\u{3c9}\u{3b9}"),
    (0xa7ce, "\u{a7ce}"),
    (0xa7d2, "\u{a7d2}"),
    (0xa7d4, "\u{a7d4}"),
    (0xa7dd, "\u{a7dd}"),
    (0xa7e2, "\u{a7e2}"),
    (0xab6c, "\u{ab6c}"),
    (0xab6d, "\u{ab6d}"),
    (0xab70, "\u{13a0}"),
    (0xab71, "\u{13a1}"),
    (0xab72, "\u{13a2}"),
    (0xab73, "\u{13a3}"),
    (0xab74, "\u{13a4}"),
    (0xab75, "\u{13a5}"),
    (0xab76, "\u{13a6}"),
    (0xab77, "\u{13a7}"),
    (0xab78, "\u{13a8}"),
    (0xab79, "\u{13a9}"),
    (0xab7a, "\u{13aa}"),
    (0xab7b, "\u{13ab}"),
    (0xab7c, "\u{13ac}"),
    (0xab7d, "\u{13ad}"),
    (0xab7e, "\u{13ae}"),
    (0xab7f, "\u{13af}"),
    (0xab80, "\u{13b0}"),
    (0xab81, "\u{13b1}"),
    (0xab82, "\u{13b2}"),
    (0xab83, "\u{13b3}"),
    (0xab84, "\u{13b4}"),
    (0xab85, "\u{13b5}"),
    (0xab86, "\u{13b6}"),
    (0xab87, "\u{13b7}"),
    (0xab88, "\u{13b8}"),
    (0xab89, "\u{13b9}"),
    (0xab8a, "\u{13ba}"),
    (0xab8b, "\u{13bb}"),
    (0xab8c, "\u{13bc}"),
    (0xab8d, "\u{13bd}"),
    (0xab8e, "\u{13be}"),
    (0xab8f, "\u{13bf}"),
    (0xab90, "\u{13c0}"),
    (0xab91, "\u{13c1}"),
    (0xab92, "\u{13c2}"),
    (0xab93, "\u{13c3}"),
    (0xab94, "\u{13c4}"),
    (0xab95, "\u{13c5}"),
    (0xab96, "\u{13c6}"),
    (0xab97, "\u{13c7}"),
    (0xab98, "\u{13c8}"),
    (0xab99, "\u{13c9}"),
    (0xab9a, "\u{13ca}"),
    (0xab9b, "\u{13cb}"),
    (0xab9c, "\u{13cc}"),
    (0xab9d, "\u{13cd}"),
    (0xab9e, "\u{13ce}"),
    (0xab9f, "\u{13cf}"),
    (0xaba0, "\u{13d0}"),
    (0xaba1, "\u{13d1}"),
    (0xaba2, "\u{13d2}"),
    (0xaba3, "\u{13d3}"),
    (0xaba4, "\u{13d4}"),
    (0xaba5, "\u{13d5}"),
    (0xaba6, "\u{13d6}"),
    (0xaba7, "\u{13d7}"),
    (0xaba8, "\u{13d8}"),
    (0xaba9, "\u{13d9}"),
    (0xabaa, "\u{13da}"),
    (0xabab, "\u{13db}"),
    (0xabac, "\u{13dc}"),
    (0xabad, "\u{13dd}"),
    (0xabae, "\u{13de}"),
    (0xabaf, "\u{13df}"),
    (0xabb0, "\u{13e0}"),
    (0xabb1, "\u{13e1}"),
    (0xabb2, "\u{13e2}"),
    (0xabb3, "\u{13e3}"),
    (0xabb4, "\u{13e4}"),
    (0xabb5, "\u{13e5}"),
    (0xabb6, "\u{13e6}"),
    (0xabb7, "\u{13e7}"),
    (0xabb8, "\u{13e8}"),
    (0xabb9, "\u{13e9}"),
    (0xabba, "\u{13ea}"),
    (0xabbb, "\u{13eb}"),
    (0xabbc, "\u{13ec}"),
    (0xabbd, "\u{13ed}"),
    (0xabbe, "\u{13ee}"),
    (0xabbf, "\u{13ef}"),
    (0xfb00, "\u{66}\u{66}"),
    (0xfb01, "\u{66}\u{69}"),
    (0xfb02, "\u{66}\u{6c}"),
    (0xfb03, "\u{66}\u{66}\u{69}"),
    (0xfb04, "\u{66}\u{66}\u{6c}"),
    (0xfb05, "\u{73}\u{74}"),
    (0xfb06, "\u{73}\u{74}"),
    (0xfb13, "\u{574}\u{576}"),
    (0xfb14, "\u{574}\u{565}"),
    (0xfb15, "\u{574}\u{56b}"),
    (0xfb16, "\u{57e}\u{576}"),
    (0xfb17, "\u{574}\u{56d}"),
    (0x16ea0, "\u{16ea0}"),
    (0x16ea1, "\u{16ea1}"),
    (0x16ea2, "\u{16ea2}"),
    (0x16ea3, "\u{16ea3}"),
    (0x16ea4, "\u{16ea4}"),
    (0x16ea5, "\u{16ea5}"),
    (0x16ea6, "\u{16ea6}"),
    (0x16ea7, "\u{16ea7}"),
    (0x16ea8, "\u{16ea8}"),
    (0x16ea9, "\u{16ea9}"),
    (0x16eaa, "\u{16eaa}"),
    (0x16eab, "\u{16eab}"),
    (0x16eac, "\u{16eac}"),
    (0x16ead, "\u{16ead}"),
    (0x16eae, "\u{16eae}"),
    (0x16eaf, "\u{16eaf}"),
    (0x16eb0, "\u{16eb0}"),
    (0x16eb1, "\u{16eb1}"),
    (0x16eb2, "\u{16eb2}"),
    (0x16eb3, "\u{16eb3}"),
    (0x16eb4, "\u{16eb4}"),
    (0x16eb5, "\u{16eb5}"),
    (0x16eb6, "\u{16eb6}"),
    (0x16eb7, "\u{16eb7}"),
    (0x16eb8, "\u{16eb8}"),
    (0x1df40, "\u{1df40}"),
    (0x1df48, "\u{1df48}"),
    (0x1df4a, "\u{1df4a}"),
    (0x1df4d, "\u{1df4d}"),
    (0x1df51, "\u{1df51}"),
    (0x1df68, "\u{1df68}"),
    (0x1df6a, "\u{1df6a}"),
    (0x1df6c, "\u{1df6c}"),
    (0x1df6e, "\u{1df6e}"),
    (0x1df72, "\u{1df72}"),
    (0x1df74, "\u{1df74}"),
    (0x1df76, "\u{1df76}"),
    (0x1df78, "\u{1df78}"),
    (0x1df7a, "\u{1df7a}"),
    (0x1df7c, "\u{1df7c}"),
    (0x1df7e, "\u{1df7e}"),
];

/// Python's `fnmatch` escaping of one literal character.
fn push_fnmatch_literal(ch: char, out: &mut String) {
    match ch {
        '\\' => out.push_str("\\\\"),
        '(' | ')' | '[' | ']' | '{' | '}' | '?' | '*' | '+' | '|' | '^' | '$' | '.' => {
            out.push('\\');
            out.push(ch);
        }
        c if c.is_ascii_control() => out.push_str(&format!("\\x{{{:x}}}", c as u32)),
        c => out.push(c),
    }
}

/// A character inside a Rust regex character class, encoded so that it is literal.
fn push_class_literal(ch: char, out: &mut String) {
    match ch {
        '\\' | ']' | '[' | '^' | '-' | '&' | '~' | '|' => {
            out.push_str(&format!("\\x{{{:x}}}", ch as u32));
        }
        c if c.is_ascii_control() => out.push_str(&format!("\\x{{{:x}}}", c as u32)),
        c => out.push(c),
    }
}

/// Translates one path segment like `fnmatch._translate(part, "[^/]*", "[^/]")`.
fn translate_fnmatch(part: &str, out: &mut String) {
    let chars: Vec<char> = part.chars().collect();
    let n = chars.len();
    const STAR: &str = "[^/]*";
    const QUESTION: &str = "[^/]";
    let mut i = 0;
    while i < n {
        let c = chars[i];
        i += 1;
        if c == '*' {
            out.push_str(STAR);
            while i < n && chars[i] == '*' {
                i += 1;
            }
        } else if c == '?' {
            out.push_str(QUESTION);
        } else if c == '[' {
            let mut j = i;
            if j < n && chars[j] == '!' {
                j += 1;
            }
            if j < n && chars[j] == ']' {
                j += 1;
            }
            while j < n && chars[j] != ']' {
                j += 1;
            }
            if j >= n {
                out.push_str("\\[");
            } else {
                let stuff: Vec<char> = chars[i..j].to_vec();
                let chunks: Vec<Vec<char>> = if !stuff.contains(&'-') {
                    vec![stuff.clone()]
                } else {
                    let mut chunks: Vec<Vec<char>> = Vec::new();
                    let mut k = if chars[i] == '!' { i + 2 } else { i + 1 };
                    loop {
                        let found = (k..j).find(|&pos| chars[pos] == '-');
                        let Some(pos) = found else { break };
                        chunks.push(chars[i..pos].to_vec());
                        i = pos + 1;
                        k = pos + 3;
                    }
                    let chunk: Vec<char> = chars[i..j].to_vec();
                    if !chunk.is_empty() {
                        chunks.push(chunk);
                    } else if let Some(last) = chunks.last_mut() {
                        last.push('-');
                    }
                    let mut k = chunks.len();
                    while k > 1 {
                        if let (Some(prev_last), Some(next_first)) = (
                            chunks[k - 2].last().copied(),
                            chunks[k - 1].first().copied(),
                        ) {
                            if prev_last > next_first {
                                let tail: Vec<char> =
                                    chunks[k - 1].iter().skip(1).copied().collect();
                                chunks[k - 2].pop();
                                chunks[k - 2].extend(tail);
                                chunks.remove(k - 1);
                            }
                        }
                        k -= 1;
                    }
                    chunks
                };
                i = j + 1;
                let mut rendered = String::new();
                for (index, item) in chunks.iter().enumerate() {
                    if index > 0 {
                        rendered.push('-');
                    }
                    for ch in item {
                        push_class_literal(*ch, &mut rendered);
                    }
                }
                if rendered.is_empty() {
                    // Empty range: never match.
                    out.push_str("[^\\s\\S]");
                } else if rendered == "!" {
                    // Negated empty range: match any character.
                    out.push('.');
                } else {
                    if rendered.starts_with('!') {
                        rendered.replace_range(0..1, "^");
                    }
                    out.push('[');
                    out.push_str(&rendered);
                    out.push(']');
                }
            }
        } else {
            push_fnmatch_literal(c, out);
        }
    }
}

/// Python's `glob.translate(..., recursive=True, include_hidden=True, seps="/")`.
fn glob_translate(pattern: &str) -> String {
    let not_sep = "[^/]";
    let one_last_segment = format!("{not_sep}+");
    let one_segment = format!("{one_last_segment}/");
    let any_segments = "(?:.+/)?";
    let any_last_segments = ".*";
    let parts: Vec<&str> = pattern.split('/').collect();
    let last_part_idx = parts.len() - 1;
    let mut results = String::new();
    for (idx, part) in parts.iter().enumerate() {
        if *part == "*" {
            results.push_str(if idx < last_part_idx {
                &one_segment
            } else {
                &one_last_segment
            });
        } else if *part == "**" {
            if idx < last_part_idx {
                if parts[idx + 1] != "**" {
                    results.push_str(any_segments);
                }
            } else {
                results.push_str(any_last_segments);
            }
        } else {
            if !part.is_empty() {
                translate_fnmatch(part, &mut results);
            }
            if idx < last_part_idx {
                results.push('/');
            }
        }
    }
    format!("(?s:{results})\\z")
}

fn compiled_glob(source: &str) -> Regex {
    static CACHE: LazyLock<Mutex<HashMap<String, Regex>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut cache = CACHE.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(regex) = cache.get(source) {
        return regex.clone();
    }
    let regex = Regex::new(&format!("\\A{source}")).expect("valid glob pattern");
    if cache.len() >= 2048 {
        cache.clear();
    }
    cache.insert(source.to_string(), regex.clone());
    regex
}

/// The first pattern that covers the path. Ignores case, since some checkouts do too.
pub fn matches<P, I>(path: &str, patterns: P) -> Option<String>
where
    P: IntoIterator<Item = I>,
    I: AsRef<str>,
{
    let folded = casefold(path);
    for pattern in patterns {
        let raw = pattern.as_ref();
        let mut candidate = raw.to_string();
        if candidate.ends_with('/') {
            candidate.push_str("**");
        }
        let folded_pattern = casefold(&candidate);
        let source = glob_translate(&folded_pattern);
        if compiled_glob(&source).is_match(&folded) {
            return Some(raw.to_string());
        }
    }
    None
}

/// Whether this is the lock file of a permitted project file in its folder or below. Package managers write it on
/// their own, whether or not somebody thought of it.
fn locks<S: AsRef<str>>(path: &str, permitted: &[S]) -> bool {
    let (folder, slash, name) = match path.rsplit_once('/') {
        Some((folder, name)) => (folder, "/", name),
        None => ("", "", path),
    };
    let Some(&project) = LOCKS.get(name) else {
        return false;
    };
    let prefix = format!("{folder}{slash}");
    let below = permitted.iter().any(|item| {
        let item = item.as_ref();
        item.starts_with(&prefix) && item.rsplit('/').next() == Some(project)
    });
    below || allowed(&format!("{prefix}{project}"), permitted)
}

fn allowed<S: AsRef<str>>(path: &str, patterns: &[S]) -> bool {
    patterns.iter().any(|pattern| {
        let source = glob_translate(pattern.as_ref());
        compiled_glob(&source).is_match(path)
    })
}

fn has_magic(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

/// Whether every path matched by `pattern` is certainly matched by one of `parents`. Unsure means no.
///
/// To name a file that decides how tests run is more than a wildcard gives, because only its exact name permits it.
pub fn is_narrower<S: AsRef<str>>(pattern: &str, parents: &[S]) -> bool {
    if parents.iter().any(|parent| parent.as_ref() == pattern) {
        return true;
    }
    if matches(pattern, TEST_TOOLING.iter().copied()).is_some() {
        return false;
    }
    if parents.iter().any(|parent| parent.as_ref() == "**") {
        return true;
    }
    if !has_magic(pattern) {
        return allowed(pattern, parents);
    }
    let fixed = &pattern[..pattern.find(['*', '?', '[']).expect("magic character")];
    parents.iter().any(|parent| {
        let parent = parent.as_ref();
        parent.ends_with("/**")
            && !has_magic(&parent[..parent.len() - 3])
            && fixed.starts_with(&parent[..parent.len() - 2])
    })
}

pub fn check_changes(changes: &[Change], contract: &TaskContract) -> (Vec<Violation>, bool) {
    let mut found: Vec<Violation> = Vec::new();
    let mut needs_review = false;

    let mut bad = |path: &str, rule: String| {
        found.push(Violation {
            path: path.to_string(),
            rule,
        });
    };

    if changes.len() > MAX_CHANGED_FILES {
        bad(
            "",
            format!(
                "{} changed files, more than {}",
                changes.len(),
                MAX_CHANGED_FILES
            ),
        );
    }
    for c in changes {
        if !c.path.chars().all(compat::is_printable) {
            bad(
                &compat::repr_str(&c.path),
                "unprintable characters in the path".to_string(),
            );
        } else if matches(&c.path, CACHES.iter().map(String::as_str)).is_some() {
            bad(
                &c.path,
                "part of a cache that is in the repository; leave it and its folder as they are"
                    .to_string(),
            );
        } else if let Some(hit) = matches(&c.path, &contract.acceptance_paths) {
            bad(
                &c.path,
                format!("acceptance test ({hit}) may not be changed by the task it judges"),
            );
        } else if let Some(hit) = matches(
            &c.path,
            PROTECTED
                .iter()
                .copied()
                .chain(SECRET_FILES.iter().copied()),
        ) {
            bad(&c.path, format!("protected file ({hit})"));
        } else if !contract.writes() {
            bad(
                &c.path,
                format!("a {} task may not change files", contract.kind),
            );
        } else if !allowed(&c.path, &contract.permitted_paths)
            && !locks(&c.path, &contract.permitted_paths)
        {
            bad(&c.path, "outside the permitted paths".to_string());
        } else if let Some(hit) = matches(&c.path, TEST_TOOLING.iter().copied()) {
            if contract.permitted_paths.iter().any(|path| path == &c.path) {
                needs_review = true;
            } else {
                bad(
                    &c.path,
                    format!(
                        "test or build configuration ({hit}) must be permitted by its exact name"
                    ),
                );
            }
        } else if matches(&c.path, DEPENDENCIES.iter().copied()).is_some() {
            needs_review = true;
        }
        if c.size > MAX_FILE_SIZE {
            bad(
                &c.path,
                format!(
                    "{} MB; files over {} MB do not belong into git",
                    c.size.div_euclid(1_000_000),
                    MAX_FILE_SIZE / 1_000_000
                ),
            );
        }
        if c.new_mode == GITLINK {
            bad(&c.path, "nested repository or submodule".to_string());
        }
        if c.new_mode == SYMLINK {
            if let Some(rule) = bad_link(c, contract) {
                bad(&c.path, rule);
            }
        }
    }
    (found, needs_review)
}

fn python_is_word(ch: char) -> bool {
    ch == '_'
        || matches!(
            get_general_category(ch),
            GeneralCategory::UppercaseLetter
                | GeneralCategory::LowercaseLetter
                | GeneralCategory::TitlecaseLetter
                | GeneralCategory::ModifierLetter
                | GeneralCategory::OtherLetter
                | GeneralCategory::DecimalNumber
                | GeneralCategory::LetterNumber
                | GeneralCategory::OtherNumber
        )
}

struct KeyPattern {
    regex: Regex,
    left_boundary: bool,
    right_boundary: bool,
}

impl KeyPattern {
    fn new(pattern: &str, left_boundary: bool, right_boundary: bool) -> Self {
        Self {
            regex: Regex::new(pattern).expect("valid key pattern"),
            left_boundary,
            right_boundary,
        }
    }

    fn find_valid(&self, text: &str, from: usize) -> Option<(usize, usize)> {
        let mut search = from;
        loop {
            let found = self.regex.find(&text[search..])?;
            let start = search + found.start();
            let end = search + found.end();
            let left_ok = !self.left_boundary
                || match text[..start].chars().next_back() {
                    Some(ch) => !python_is_word(ch),
                    None => true,
                };
            let right_ok = !self.right_boundary
                || match text[end..].chars().next() {
                    Some(ch) => !python_is_word(ch),
                    None => true,
                };
            if left_ok && right_ok {
                return Some((start, end));
            }
            let ch = text[start..].chars().next().expect("nonempty match");
            search = start + ch.len_utf8();
        }
    }
}

static KEY_PATTERNS: LazyLock<[KeyPattern; 8]> = LazyLock::new(|| {
    [
        KeyPattern::new(BEGIN, false, false),
        KeyPattern::new(r"gh[pousr]_[A-Za-z0-9]{36,}", true, false),
        KeyPattern::new(r"github_pat_[A-Za-z0-9_]{40,}", true, false),
        KeyPattern::new(r"glpat-[\p{L}\p{N}_-]{20,}", true, false),
        KeyPattern::new(r"sk-[A-Za-z0-9_-]{32,}", true, false),
        KeyPattern::new(r"AKIA[0-9A-Z]{16}", true, true),
        KeyPattern::new(r"AIza[\p{L}\p{N}_-]{35,}", true, false),
        KeyPattern::new(r"xox[abprs]-[\p{L}\p{N}_-]{20,}", true, false),
    ]
});

struct KeyMatches<'a> {
    text: &'a str,
    candidates: Vec<Option<(usize, usize)>>,
}

impl<'a> KeyMatches<'a> {
    fn new(text: &'a str) -> Self {
        let candidates = KEY_PATTERNS
            .iter()
            .map(|pattern| pattern.find_valid(text, 0))
            .collect();
        Self { text, candidates }
    }

    fn next(&mut self) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize, usize)> = None;
        for (index, candidate) in self.candidates.iter().enumerate() {
            let Some((start, end)) = *candidate else {
                continue;
            };
            if best
                .map(|(best_start, best_index, _)| (start, index) < (best_start, best_index))
                .unwrap_or(true)
            {
                best = Some((start, index, end));
            }
        }
        let (start, _, end) = best?;
        for (i, candidate) in self.candidates.iter_mut().enumerate() {
            if let Some((candidate_start, _)) = *candidate {
                if candidate_start < end {
                    *candidate = KEY_PATTERNS[i].find_valid(self.text, end);
                }
            }
        }
        Some((start, end))
    }
}

fn keys_contains(text: &str) -> bool {
    KeyMatches::new(text).next().is_some()
}

fn keys_replace(text: &str) -> String {
    let mut matches = KeyMatches::new(text);
    let Some((first_start, first_end)) = matches.next() else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..first_start]);
    out.push_str(REMOVED);
    let mut cursor = first_end;
    while let Some((start, end)) = matches.next() {
        out.push_str(&text[cursor..start]);
        out.push_str(REMOVED);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

// Python's `\s`, including the four control characters that `str.isspace` knows.
const PY_SPACE: &str = "[\t\n\u{0b}\u{0c}\r\u{1c}-\u{20}\u{85}\u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}]";
const PY_NONSPACE: &str = "[^\t\n\u{0b}\u{0c}\r\u{1c}-\u{20}\u{85}\u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}]";

static BLOCK_KEYS: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = format!("{BEGIN}(?:.*?{END}|{PY_NONSPACE}*(?:{PY_SPACE}+{PY_NONSPACE}{{20,}})*)");
    RegexBuilder::new(&pattern)
        .dot_matches_new_line(true)
        .build()
        .expect("valid block key pattern")
});

fn block_replace(text: &str) -> String {
    if !text.contains("-----BEGIN ") {
        return text.to_string();
    }
    BLOCK_KEYS.replace_all(text, REMOVED).into_owned()
}

/// Also without zero bytes: they stand between the letters in UTF-16, but between the fields in other files.
pub fn has_key(text: &str) -> bool {
    keys_contains(text) || keys_contains(&text.replace('\0', ""))
}

fn line_has_key(line: &str) -> bool {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n && i < 8 && matches!(bytes[i], b' ' | b'\t' | b'+' | b'-' | b'|' | b'>') {
        i += 1;
    }
    let body_start = i;
    while i < n && matches!(bytes[i], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/') {
        i += 1;
    }
    if i - body_start < 60 {
        return false;
    }
    let mut equals = 0;
    while i < n && bytes[i] == b'=' && equals < 2 {
        i += 1;
        equals += 1;
    }
    let mut trailing = 0;
    while i < n
        && trailing < 4
        && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'"' | b'\'' | b',' | b'\\')
    {
        i += 1;
        trailing += 1;
    }
    if i != n {
        return false;
    }
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    for &byte in bytes {
        match byte {
            b'a'..=b'z' => has_lower = true,
            b'A'..=b'Z' => has_upper = true,
            b'0'..=b'9' => has_digit = true,
            _ => {}
        }
    }
    has_lower && has_upper && has_digit
}

fn lines_replace(text: &str) -> String {
    if !text.contains('\n') {
        return text.to_string();
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push((start, index));
            start = index + 1;
        }
    }
    ranges.push((start, text.len()));
    let flags: Vec<bool> = ranges
        .iter()
        .map(|&(line_start, line_end)| line_has_key(&text[line_start..line_end]))
        .collect();
    if !flags.iter().any(|&flag| flag) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < ranges.len() {
        if flags[i] {
            let mut j = i + 1;
            while j < ranges.len() && flags[j] {
                j += 1;
            }
            if j - i >= 2 {
                out.push_str(&text[cursor..ranges[i].0]);
                out.push_str(REMOVED);
                cursor = ranges[j - 1].1;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn redact_once(text: &str) -> String {
    let text = block_replace(text);
    let text = keys_replace(&text);
    lines_replace(&text)
}

/// Without keys. Has to come before a text is cut, because nobody recognises half a key.
pub fn redact(text: &str) -> String {
    let text = redact_once(text);
    if text.contains('\0') {
        redact_once(&text.replace('\0', ""))
    } else {
        text
    }
}

/// Lines only end at `\n` here, as for git.
pub fn key_lines(text: &str) -> Vec<String> {
    if !has_key(text) {
        return Vec::new();
    }
    text.split('\n')
        .filter(|line| has_key(line))
        .map(str::to_string)
        .collect()
}

fn posix_dirname(path: &str) -> String {
    let Some(index) = path.rfind('/') else {
        return String::new();
    };
    let mut head = &path[..=index];
    if !head.is_empty() && head.bytes().any(|byte| byte != b'/') {
        while head.ends_with('/') {
            head = &head[..head.len() - 1];
        }
    }
    head.to_string()
}

fn posix_join(first: &str, second: &str) -> String {
    if second.starts_with('/') {
        return second.to_string();
    }
    if first.is_empty() {
        return second.to_string();
    }
    if first.ends_with('/') {
        format!("{first}{second}")
    } else {
        format!("{first}/{second}")
    }
}

fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let initial_slashes = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else if path.starts_with('/') {
        1
    } else {
        0
    };
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            if initial_slashes == 0 && components.is_empty() {
                components.push(component);
            } else if let Some(last) = components.last() {
                if *last == ".." {
                    components.push(component);
                } else {
                    components.pop();
                }
            }
        } else {
            components.push(component);
        }
    }
    let joined = components.join("/");
    if initial_slashes > 0 {
        format!("{}{joined}", "/".repeat(initial_slashes))
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn bad_link(change: &Change, contract: &TaskContract) -> Option<String> {
    let target = change.link_target.as_deref().unwrap_or("");
    if target.is_empty() || target.starts_with('/') {
        return Some("symlink to an absolute path".to_string());
    }
    let joined = posix_join(&posix_dirname(&change.path), target);
    let resolved = posix_normpath(&joined);
    if resolved == ".." || resolved.starts_with("../") {
        return Some("symlink that leaves the repository".to_string());
    }
    if matches(
        &resolved,
        PROTECTED
            .iter()
            .copied()
            .chain(SECRET_FILES.iter().copied())
            .chain(contract.acceptance_paths.iter().map(String::as_str)),
    )
    .is_some()
    {
        return Some("symlink to a protected file".to_string());
    }
    None
}

fn read_text_universal(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    if !text.contains('\r') {
        return Some(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn relative_posix(folder: &Path, root: &Path) -> String {
    let relative = folder.strip_prefix(root).unwrap_or(folder);
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn read_folder(folder: &Path) -> (Vec<(String, PathBuf, bool)>, Vec<(String, PathBuf)>) {
    let mut dirs: Vec<(String, PathBuf, bool)> = Vec::new();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let Ok(entries) = fs::read_dir(folder) else {
        return (dirs, files);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let is_dir = fs::metadata(&path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false);
        let is_symlink = fs::symlink_metadata(&path)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        if is_dir {
            dirs.push((name, path, is_symlink));
        } else {
            files.push((name, path));
        }
    }
    (dirs, files)
}

/// Look for planted git metadata. Must pass before the host runs git here, because git would read it.
pub fn scan_worktree(root: &Path, git_file: &str) -> Vec<Violation> {
    let mut found: Vec<Violation> = Vec::new();
    let git_path = root.join(".git");
    let is_symlink = fs::symlink_metadata(&git_path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    let top_ok = !is_symlink
        && read_text_universal(&git_path)
            .map(|text| text == git_file)
            .unwrap_or(false);
    if !top_ok {
        found.push(Violation {
            path: ".git".to_string(),
            rule: "the worktree's git link was changed".to_string(),
        });
    }
    fn visit(root: &Path, folder: &Path, found: &mut Vec<Violation>) {
        let (mut dirs, files) = read_folder(folder);
        let where_ = relative_posix(folder, root);
        let names: HashSet<String> = dirs
            .iter()
            .map(|(name, _, _)| casefold(name))
            .chain(files.iter().map(|(name, _)| casefold(name)))
            .collect();
        if where_ != "." && names.contains(".git") {
            found.push(Violation {
                path: format!("{where_}/.git"),
                rule: "nested git repository".to_string(),
            });
        }
        if names.contains("head") && names.contains("objects") && names.contains("refs") {
            found.push(Violation {
                path: where_.clone(),
                rule: "bare git repository".to_string(),
            });
        }
        if where_ == "." {
            dirs.retain(|(name, _, _)| name != ".git");
        }
        for (_, path, is_symlink) in dirs {
            if !is_symlink {
                visit(root, &path, found);
            }
        }
    }
    visit(root, root, &mut found);
    found
}

/// Files to hide from sandboxed agents and builds.
pub fn secret_files(root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    fn visit(root: &Path, folder: &Path, found: &mut Vec<PathBuf>) {
        let (mut dirs, files) = read_folder(folder);
        dirs.retain(|(name, _, _)| name != ".git");
        for (name, path) in files {
            if name.ends_with(".example")
                || name.ends_with(".sample")
                || name.ends_with(".template")
            {
                continue;
            }
            let relative = relative_posix(&path, root);
            if matches(&relative, SECRET_FILES.iter().copied()).is_some() {
                found.push(path);
            }
        }
        for (_, path, is_symlink) in dirs {
            if !is_symlink {
                visit(root, &path, found);
            }
        }
    }
    visit(root, root, &mut found);
    found
}
