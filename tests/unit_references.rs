mod common;

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};

use ai_council::references::{
    LeftOut, MAX_LISTED, ReferenceError, ReferenceReader, ReferenceRefused, Taken,
    check_reference, note, take, take_with_limits,
};
use nix::sys::stat::Mode;
use tempfile::TempDir;
use tokio::task::LocalSet;

use common::base::PRIVATE;

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn sh(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn copied(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, folder: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_file() {
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                found.insert(name, fs::read(&path).unwrap());
            } else if path.is_dir() {
                walk(root, &path, found);
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(folder, folder, &mut found);
    found
}

fn files(entries: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
    entries
        .iter()
        .map(|(name, text)| (name.to_string(), text.as_bytes().to_vec()))
        .collect()
}

fn expected_taken(name: &str, files: usize, left_out: &[(&str, &str)]) -> Taken {
    Taken {
        name: name.to_string(),
        files,
        left_out: left_out
            .iter()
            .map(|(name, why)| (name.to_string(), why.to_string()))
            .collect(),
    }
}

fn assert_refused(error: ReferenceError, needle: &str) {
    match error {
        ReferenceError::Refused(ReferenceRefused(message)) => {
            assert!(message.contains(needle), "{message}")
        }
        other => panic!("expected ReferenceRefused, got {other:?}"),
    }
}

fn repo(tmp: &Path) -> PathBuf {
    let repo = tmp.join("repo");
    fs::create_dir(&repo).unwrap();
    sh(&repo, &["init", "-q"]);
    repo
}

fn refs() -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("refs");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.py"), "x = 1\n").unwrap();
    fs::write(root.join("sub/b.py"), "y = 2\n").unwrap();
    fs::write(root.join("sub/c.py"), "z = 3\n").unwrap();
    (tmp, root)
}

static ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

struct EnvGuard {
    key: &'static str,
    old: Option<std::ffi::OsString>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.old {
            Some(old) => unsafe {
                env::set_var(self.key, old);
            },
            None => unsafe {
                env::remove_var(self.key);
            },
        }
    }
}

fn with_home<T>(f: impl FnOnce(&Path) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _guard = EnvGuard {
        key: "HOME",
        old: env::var_os("HOME"),
    };
    unsafe {
        env::set_var("HOME", tmp.path());
    }
    fs::create_dir_all(tmp.path().join("state/inner")).unwrap();
    fs::create_dir(tmp.path().join(".ssh")).unwrap();
    fs::create_dir(tmp.path().join("project")).unwrap();
    f(tmp.path())
}

#[tokio::test]
async fn test_take_of_a_repository_copies_only_followed_files_with_present_content() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::write(repo.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(repo.join("kept.txt"), "old\n").unwrap();
        fs::write(repo.join("gone.txt"), "deleted\n").unwrap();
        sh(&repo, &["add", ".gitignore", "kept.txt", "gone.txt"]);
        fs::write(repo.join("kept.txt"), "new\n").unwrap();
        fs::remove_file(repo.join("gone.txt")).unwrap();
        fs::write(repo.join("new.txt"), "untracked\n").unwrap();
        fs::write(repo.join("ignored.txt"), "ignored\n").unwrap();

        let taken = take(
            &[repo],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("repo", 2, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/repo")),
            files(&[(".gitignore", "ignored.txt\n"), ("kept.txt", "new\n")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_what_git_follows_is_copied_whatever_its_name() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::create_dir(repo.join("node_modules")).unwrap();
        fs::write(repo.join("node_modules/own.js"), "a").unwrap();
        sh(&repo, &["add", "."]);
        assert_eq!(
            take(
                &[repo],
                &tmp.path().join("into"),
                &tmp.path().join("state")
            )
            .await
            .unwrap(),
            vec![expected_taken("repo", 1, &[])]
        );
    })
    .await;
}

#[tokio::test]
async fn test_take_of_a_repository_that_follows_nothing_copies_unignored_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::write(repo.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(repo.join("a.txt"), "a\n").unwrap();
        fs::write(repo.join("ignored.txt"), "hidden\n").unwrap();

        let taken = take(
            &[repo],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("repo", 2, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/repo")),
            files(&[(".gitignore", "ignored.txt\n"), ("a.txt", "a\n")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_take_of_a_folder_in_a_repository_copies_only_its_followed_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::write(repo.join(".gitignore"), "*.log\nignored.txt\nbuild/\n").unwrap();
        let sub = repo.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("followed.txt"), "yes\n").unwrap();
        fs::write(sub.join("untracked.txt"), "no\n").unwrap();
        fs::write(sub.join("ignored.log"), "no\n").unwrap();
        sh(&repo, &["add", "sub/followed.txt"]);

        let taken = take(
            &[sub],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("sub", 1, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/sub")),
            files(&[("followed.txt", "yes\n")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_take_of_a_folder_with_nothing_followed_copies_what_git_does_not_ignore() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        let plain = repo.join("plain");
        fs::create_dir(&plain).unwrap();
        fs::write(plain.join("a.txt"), "a\n").unwrap();
        fs::write(plain.join("b.log"), "no\n").unwrap();

        let taken = take(
            &[plain],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("plain", 1, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/plain")),
            files(&[("a.txt", "a\n")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_take_of_a_folder_ignored_by_git_copies_all_its_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::write(repo.join(".gitignore"), "build/\n").unwrap();
        let build = repo.join("build");
        fs::create_dir(&build).unwrap();
        fs::write(build.join("x.py"), "x = 1\n").unwrap();
        fs::write(build.join("notes.txt"), "notes\n").unwrap();

        let taken = take(
            &[build],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("build", 2, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/build")),
            files(&[("notes.txt", "notes\n"), ("x.py", "x = 1\n")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_take_of_a_folder_without_git_copies_all_but_caches() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("folder");
        fs::create_dir_all(folder.join("__pycache__")).unwrap();
        fs::write(folder.join("__pycache__/x.pyc"), "x").unwrap();
        fs::write(folder.join("stray.pyc"), "x").unwrap();
        fs::create_dir(folder.join("node_modules")).unwrap();
        fs::write(folder.join("node_modules/a.js"), "a").unwrap();
        fs::create_dir(folder.join("target")).unwrap();
        fs::write(folder.join("target/x"), "x").unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();

        let taken = take(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("folder", 2, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/folder")),
            files(&[("a.txt", "a"), ("target/x", "x")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_git_repository_inside_a_folder_gives_only_its_followed_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let outer = tmp.path().join("outer");
        fs::create_dir(&outer).unwrap();
        fs::write(outer.join("a.txt"), "a").unwrap();
        let inner = outer.join("inner");
        fs::create_dir(&inner).unwrap();
        sh(&inner, &["init", "-q"]);
        fs::write(inner.join("kept.txt"), "kept").unwrap();
        fs::write(inner.join("stray.txt"), "stray").unwrap();
        sh(&inner, &["add", "kept.txt"]);

        let taken = take(
            &[outer],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("outer", 2, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/outer")),
            files(&[("a.txt", "a"), ("inner/kept.txt", "kept")])
        );
    })
    .await;
}


#[tokio::test]
async fn test_a_tracked_nested_repository_gives_only_its_followed_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let outer = repo(tmp.path());
        let inner = outer.join("inner");
        fs::create_dir(&inner).unwrap();
        sh(&inner, &["init", "-q"]);
        fs::write(inner.join("kept.txt"), "kept").unwrap();
        fs::write(inner.join("stray.txt"), "stray").unwrap();
        sh(&inner, &["add", "kept.txt"]);
        sh(
            &inner,
            &["-c", "user.name=u", "-c", "user.email=u@x", "commit", "-qm", "inner"],
        );
        sh(&outer, &["add", "inner"]);

        let taken = take(
            &[outer],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("repo", 1, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/repo")),
            files(&[("inner/kept.txt", "kept")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_gitlink_without_git_metadata_does_not_copy_local_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let outer = repo(tmp.path());
        fs::write(outer.join("keep.txt"), "keep").unwrap();
        let inner = outer.join("inner");
        fs::create_dir(&inner).unwrap();
        sh(&inner, &["init", "-q"]);
        fs::write(inner.join("tracked.txt"), "tracked").unwrap();
        sh(&inner, &["add", "tracked.txt"]);
        sh(
            &inner,
            &["-c", "user.name=u", "-c", "user.email=u@x", "commit", "-qm", "inner"],
        );
        sh(&outer, &["add", "keep.txt", "inner"]);
        fs::remove_dir_all(inner.join(".git")).unwrap();
        fs::write(inner.join("private.txt"), "private").unwrap();

        let taken = take(
            &[outer],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("repo", 1, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/repo")),
            files(&[("keep.txt", "keep")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_subfolder_refused_by_git_is_a_refusal_not_an_ordinary_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let outer = tmp.path().join("outer");
    let sub = outer.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(outer.join(".git"), "not a gitfile\n").unwrap();
    fs::write(sub.join("notes.txt"), "notes").unwrap();
    local(async {
        let error = take(
            &[sub],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap_err();
        assert_refused(error, "invalid gitfile");
        assert!(!tmp.path().join("into").exists());
    })
    .await;
}

#[tokio::test]
async fn test_folder_names_use_pythons_word_characters() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("Cafe\u{301}");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("f.txt"), "x").unwrap();

        let taken = take(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(
            taken.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(),
            vec!["Cafe"]
        );
        assert_eq!(
            copied(&tmp.path().join("into/Cafe")),
            files(&[("f.txt", "x")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_non_utf8_file_in_a_repository_is_reported_as_unprintable() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::write(repo.join("a.txt"), "a").unwrap();
        let name = OsString::from_vec(b"caf\xe9.txt".to_vec());
        fs::write(repo.join(&name), "x").unwrap();
        sh(&repo, &["add", "-A"]);

        let taken = take(
            &[repo],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(
            taken,
            vec![expected_taken(
                "repo",
                1,
                &[("'caf\\udce9.txt'", "unprintable name")]
            )]
        );
        assert_eq!(
            copied(&tmp.path().join("into/repo")),
            files(&[("a.txt", "a")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_non_utf8_file_and_folder_without_git_are_reported_as_unprintable() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();
        let bad_file = OsString::from_vec(b"caf\xe9.txt".to_vec());
        fs::write(folder.join(&bad_file), "x").unwrap();
        let bad_folder = folder.join(OsString::from_vec(b"dir\xe9".to_vec()));
        fs::create_dir(&bad_folder).unwrap();
        fs::write(bad_folder.join("inside.txt"), "in").unwrap();

        let taken = take(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(
            taken,
            vec![expected_taken(
                "folder",
                1,
                &[
                    ("'caf\\udce9.txt'", "unprintable name"),
                    ("'dir\\udce9/inside.txt'", "unprintable name"),
                ]
            )]
        );
        assert_eq!(
            copied(&tmp.path().join("into/folder")),
            files(&[("a.txt", "a")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_tracked_file_replaced_by_a_folder_does_not_copy_untracked_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        fs::write(repo.join("config"), "old").unwrap();
        fs::write(repo.join(".gitignore"), "config/passwords.txt\n").unwrap();
        sh(&repo, &["add", "config", ".gitignore"]);
        fs::remove_file(repo.join("config")).unwrap();
        fs::create_dir(repo.join("config")).unwrap();
        fs::write(repo.join("config/passwords.txt"), "secret").unwrap();

        let taken = take(
            &[repo],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(
            taken,
            vec![expected_taken(
                "repo",
                1,
                &[("config", "no ordinary file")]
            )]
        );
        assert_eq!(
            copied(&tmp.path().join("into/repo")),
            files(&[(".gitignore", "config/passwords.txt\n")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_relative_folder_does_not_copy_state() {
    struct CwdGuard(PathBuf);
    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = env::set_current_dir(&self.0);
        }
    }
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _guard = CwdGuard(env::current_dir().unwrap());
    env::set_current_dir(tmp.path()).unwrap();
    let project = PathBuf::from("project");
    fs::create_dir_all(project.join("state")).unwrap();
    fs::write(project.join("a.txt"), "a").unwrap();
    fs::write(project.join("state/login.txt"), "login").unwrap();
    let into = tmp.path().join("into");
    local(async {
        let taken = take(&[PathBuf::from("project")], &into, &project.join("state"))
            .await
            .unwrap();
        assert_eq!(taken, vec![expected_taken("project", 1, &[])]);
    })
    .await;
    assert_eq!(
        copied(&into.join("project")),
        files(&[("a.txt", "a")])
    );
}

#[tokio::test]
async fn test_left_out_keeps_visit_order_in_the_summary() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("folder");
        fs::create_dir_all(folder.join("config")).unwrap();
        fs::write(folder.join("keep.txt"), "keep").unwrap();
        fs::write(folder.join("config/.env"), "SECRET=1\n").unwrap();
        for n in 0..5 {
            fs::write(folder.join(format!("config.{n}.key")), "key").unwrap();
        }

        let taken = take(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        let item = &taken[0];
        assert_eq!(
            item.left_out.keys().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "config/.env",
                "config.0.key",
                "config.1.key",
                "config.2.key",
                "config.3.key",
                "config.4.key"
            ]
        );
        assert_eq!(
            item.to_string(),
            "Reference /references/folder: 1 files. Left out: config/.env (can contain secrets); config.0.key (can contain secrets); config.1.key (can contain secrets); config.2.key (can contain secrets); config.3.key (can contain secrets) and 1 more"
        );
    })
    .await;
}

#[tokio::test]
async fn test_folder_names_are_casefolded_like_python() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("Stra\u{df}e");
        let second = tmp.path().join("STRA\u{1e9e}E");
        for folder in [&first, &second] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("f.txt"), "x").unwrap();
        }

        let taken = take(
            &[first, second],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(
            taken.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(),
            vec!["Stra\u{df}e", "STRA\u{1e9e}E-2"]
        );
    })
    .await;
}

#[tokio::test]
async fn test_left_out_reasons_and_env_example() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "outside").unwrap();
        let folder = tmp.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join(".env"), "SECRET=1\n").unwrap();
        fs::write(folder.join(".env.example"), "SECRET=\n").unwrap();
        fs::write(folder.join("notes.txt"), format!("{}\n", PRIVATE.0)).unwrap();
        symlink(&outside, folder.join("link.txt")).unwrap();
        symlink(&folder, folder.join("loop")).unwrap();
        OpenOptions::new()
            .write(true)
            .create(true)
            .open(folder.join("big.bin"))
            .unwrap()
            .set_len(5_000_001)
            .unwrap();
        nix::unistd::mkfifo(
            &folder.join("pipe"),
            Mode::from_bits_truncate(0o600),
        )
        .unwrap();

        let taken = take(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        let expected = expected_taken(
            "folder",
            1,
            &[
                (".env", "can contain secrets"),
                ("big.bin", "over 5 MB"),
                ("link.txt", "a link"),
                ("loop", "a link"),
                ("notes.txt", "holds a key"),
                ("pipe", "no ordinary file"),
            ],
        );
        assert_eq!(taken, vec![expected]);
        assert_eq!(
            copied(&tmp.path().join("into/folder")),
            files(&[(".env.example", "SECRET=\n")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_a_followed_file_under_a_folder_that_became_a_link_is_not_copied() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo(tmp.path());
        let sub = repo.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("a.txt"), "inside").unwrap();
        fs::write(repo.join("keep.txt"), "keep").unwrap();
        sh(&repo, &["add", "sub/a.txt", "keep.txt"]);
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("a.txt"), "outside").unwrap();
        fs::rename(&sub, tmp.path().join("moved")).unwrap();
        symlink(&outside, &sub).unwrap();

        let taken = take(
            &[repo],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(
            taken,
            vec![expected_taken("repo", 1, &[("sub/a.txt", "not readable")])]
        );
        assert_eq!(
            copied(&tmp.path().join("into/repo")),
            files(&[("keep.txt", "keep")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_nothing_below_state_is_copied() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("folder");
        let state = folder.join("state");
        fs::create_dir_all(state.join("deep")).unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();
        fs::write(state.join("login.txt"), "login").unwrap();
        fs::write(state.join("deep/x.txt"), "deep").unwrap();

        let taken = take(&[folder], &tmp.path().join("into"), &state)
            .await
            .unwrap();

        assert_eq!(taken, vec![expected_taken("folder", 1, &[])]);
        assert_eq!(
            copied(&tmp.path().join("into/folder")),
            files(&[("a.txt", "a")])
        );
    })
    .await;
}

#[tokio::test]
async fn test_folder_names_are_made_unique_and_clean() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("a/lib");
        let second = tmp.path().join("b/lib");
        let old = tmp.path().join("my lib (old)");
        for folder in [&first, &second, &old] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("f.txt"), "x").unwrap();
        }

        let taken = take(
            &[first, second, old],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(
            taken.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(),
            vec!["lib", "lib-2", "my-lib-old"]
        );
        for name in ["lib", "lib-2", "my-lib-old"] {
            assert_eq!(
                copied(&tmp.path().join("into").join(name)),
                files(&[("f.txt", "x")])
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_take_refuses_when_nothing_is_left_to_copy() {
    local(async {
        for secret in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("empty");
            fs::create_dir(&folder).unwrap();
            if secret {
                fs::write(folder.join(".env"), "SECRET=1\n").unwrap();
            }
            let error = take(
                &[folder],
                &tmp.path().join("into"),
                &tmp.path().join("state"),
            )
            .await
            .unwrap_err();
            assert_refused(error, "there is nothing in");
        }
    })
    .await;
}

#[tokio::test]
async fn test_take_refuses_too_many_files() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("many");
        fs::create_dir(&folder).unwrap();
        for n in 0..3 {
            fs::write(folder.join(format!("{n}.txt")), "x").unwrap();
        }
        let error = take_with_limits(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
            2,
            1_000_000,
        )
        .await
        .unwrap_err();
        assert_refused(error, "more than 2 files");
    })
    .await;
}

#[tokio::test]
async fn test_take_refuses_too_many_bytes() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("big");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.txt"), "123456").unwrap();
        let error = take_with_limits(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
            1000,
            5,
        )
        .await
        .unwrap_err();
        assert_refused(error, "more than 0 MB");
    })
    .await;
}

#[tokio::test]
async fn test_take_keeps_executable_files_executable() {
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("prog");
        fs::create_dir(&folder).unwrap();
        let run = folder.join("run.sh");
        fs::write(&run, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
        let plain = folder.join("plain.txt");
        fs::write(&plain, "x").unwrap();
        fs::set_permissions(&plain, fs::Permissions::from_mode(0o600)).unwrap();

        let taken = take(
            &[folder],
            &tmp.path().join("into"),
            &tmp.path().join("state"),
        )
        .await
        .unwrap();

        assert_eq!(taken, vec![expected_taken("prog", 2, &[])]);
        assert_eq!(
            fs::metadata(tmp.path().join("into/prog/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(tmp.path().join("into/prog/plain.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
    })
    .await;
}

#[test]
fn test_check_reference_refuses_state_its_folders_ssh_and_missing() {
    with_home(|home| {
        for (name, why) in [
            ("state", "logins of the office"),
            ("state/inner", "logins of the office"),
            (".ssh", "may hold credentials"),
            ("missing", "not a folder"),
        ] {
            let error = check_reference(&home.join(name), &home.join("state")).unwrap_err();
            assert!(error.to_string().contains(why), "{name}: {error}");
        }
    });
}

#[test]
fn test_check_reference_accepts_a_normal_project() {
    with_home(|home| {
        assert_eq!(
            check_reference(&home.join("project"), &home.join("state")).unwrap(),
            fs::canonicalize(home.join("project")).unwrap()
        );
    });
}

#[test]
fn test_taken_str_names_files_and_at_most_five_left_out() {
    let left_out: LeftOut = (0..7)
        .map(|n| (format!("f{n}.txt"), format!("reason {n}")))
        .collect();
    let shown =
        "f0.txt (reason 0); f1.txt (reason 1); f2.txt (reason 2); f3.txt (reason 3); f4.txt (reason 4)";
    assert_eq!(
        Taken {
            name: "lib".to_string(),
            files: 3,
            left_out,
        }
        .to_string(),
        format!("Reference /references/lib: 3 files. Left out: {shown} and 2 more")
    );
}

#[test]
fn test_taken_str_without_left_out_names_only_the_file_count() {
    assert_eq!(
        Taken {
            name: "lib".to_string(),
            files: 3,
            left_out: LeftOut::new(),
        }
        .to_string(),
        "Reference /references/lib: 3 files"
    );
}

#[test]
fn test_note_is_empty_for_a_missing_or_empty_folder() {
    for written in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let empty = tmp.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert_eq!(note(&tmp.path().join("missing"), written).unwrap(), "");
        assert_eq!(note(&empty, written).unwrap(), "");
    }
}

#[test]
fn test_note_names_every_reference_and_how_to_read_it() {
    for written in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["lib", "alpha"] {
            fs::create_dir(tmp.path().join(name)).unwrap();
        }
        let said = note(tmp.path(), written).unwrap();
        assert!(said.contains("\n- /references/alpha\n- /references/lib\n"), "{said}");
        assert_eq!(said.contains("`need_files`"), written);
    }
}

#[test]
fn test_reference_reader_owns_only_paths_below_references() {
    for (path, owned) in [
        ("/references", true),
        ("/references/a/x.py", true),
        ("/referencesx/a", false),
        ("references/a", false),
        ("src/a.py", false),
    ] {
        assert_eq!(ReferenceReader::owns(path), owned, "{path}");
    }
}

#[test]
fn test_listing_shows_all_files_with_whole_path() {
    let (_tmp, root) = refs();
    let expected = [
        "Files of the references:",
        "/references/a.py",
        "/references/sub/b.py",
        "/references/sub/c.py",
    ]
    .join("\n");
    assert_eq!(ReferenceReader::new(root, 1000).listing(), expected);
}

#[test]
fn test_listing_shows_folders_when_there_are_too_many_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("many");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    fs::write(root.join("a/1"), "1").unwrap();
    fs::write(root.join("a/2"), "2").unwrap();
    fs::write(root.join("b/3"), "3").unwrap();
    let mut reader = ReferenceReader::new(root, 1000);
    reader.max_listed = 2;
    assert_eq!(MAX_LISTED, 600);
    let expected = [
        "Folders of the references; ask for one of them to see what is in it:",
        "/references/a/ (2 files)",
        "/references/b/ (1 files)",
    ]
    .join("\n");
    assert_eq!(reader.listing(), expected);
}

#[test]
fn test_quote_shows_a_file_with_its_path() {
    let (_tmp, root) = refs();
    assert_eq!(
        ReferenceReader::new(root, 1000).quote(["/references/a.py"], None),
        "File /references/a.py:\n```\nx = 1\n\n```"
    );
}

#[test]
fn test_quote_spends_budget_for_a_file() {
    let (_tmp, root) = refs();
    let mut reader = ReferenceReader::new(root, 1000);
    reader.quote(["/references/a.py"], None);
    assert_eq!(reader.left(), 1000 - "x = 1\n".chars().count());
}

#[test]
fn test_quote_lists_the_files_of_a_folder() {
    let (_tmp, root) = refs();
    let expected = [
        "Files in /references/sub/:",
        "/references/sub/b.py",
        "/references/sub/c.py",
    ]
    .join("\n");
    assert_eq!(
        ReferenceReader::new(root, 1000).quote(["/references/sub"], None),
        expected
    );
}

#[test]
fn test_quote_spends_budget_for_a_list() {
    let (_tmp, root) = refs();
    let mut reader = ReferenceReader::new(root, 1000);
    let text = reader.quote(["/references/sub"], None);
    assert_eq!(reader.left(), 1000 - text.chars().count());
}

#[test]
fn test_quote_refuses_a_path_out_of_the_references() {
    let (_tmp, root) = refs();
    let expected = "File '/references/../x': [there is no such file]";
    assert_eq!(
        ReferenceReader::new(root, 1000).quote(["/references/../x"], None),
        expected
    );
}
