mod common;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ai_council::remote::{self, Origin};
use tempfile::TempDir;
use tokio::task::LocalSet;

use common::base;

static PERSON_CONFIG: OnceLock<TempDir> = OnceLock::new();

fn ensure_person() {
    PERSON_CONFIG.get_or_init(|| {
        let folder = tempfile::tempdir().expect("person folder");
        let path = base::write_gitconfig(folder.path());
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &path);
        }
        folder
    });
}

async fn local<F: Future>(future: F) -> F::Output {
    LocalSet::new().run_until(future).await
}

fn repo(parent: &Path) -> PathBuf {
    let folder = parent.join("source");
    base::init_repo(&folder, &[]);
    folder
}

fn set_origin(source: &Path, address: &str) {
    base::git(source, &["remote", "add", "origin", address]);
}

#[test]
fn test_addresses_of_github() {
    for (address, found) in [
        ("git@github.com:lea/shop.git", Some("lea/shop")),
        ("ssh://git@github.com/lea/shop", Some("lea/shop")),
        ("ssh://git@ssh.github.com:443/lea/shop.git", Some("lea/shop")),
        (
            "https://lea:secret@github.com/lea/shop.git/",
            Some("lea/shop"),
        ),
        ("https://github.com.evil.org/lea/shop", None),
        ("https://evil.org/github.com/lea/shop", None),
        ("git@github.com:lea/shop/more", None),
    ] {
        assert_eq!(remote::GITHUB(address).as_deref(), found, "{address}");
    }
}

#[tokio::test]
async fn test_where_the_pull_request_goes() {
    ensure_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let source = repo(tmp.path());
        set_origin(&source, "git@github.com:lea/shop.git");
        assert_eq!(
            remote::origin(&source).await.unwrap(),
            Origin {
                repository: "lea/shop".to_string(),
                base: "main".to_string(),
            }
        );
        for (address, why) in [
            ("https://example.org/a/b", "not on github"),
            (
                "https://lea:secret@github.com/lea/shop",
                "contains a login",
            ),
        ] {
            base::git(&source, &["remote", "set-url", "origin", address]);
            let error = remote::origin(&source).await.unwrap_err().to_string();
            assert!(error.contains(why), "{address}: {error}");
            assert!(!error.contains("secret"), "{address}: {error}");
        }
        base::git(&source, &["remote", "remove", "origin"]);
        let error = remote::origin(&source).await.unwrap_err().to_string();
        assert!(error.contains("no remote"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn test_origin_needs_a_branch() {
    ensure_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let source = repo(tmp.path());
        set_origin(&source, "git@github.com:lea/shop.git");
        base::git(&source, &["checkout", "--detach", "HEAD"]);
        let error = remote::origin(&source).await.unwrap_err().to_string();
        assert!(error.contains("is not on a branch"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn test_several_push_addresses_are_refused() {
    ensure_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let source = repo(tmp.path());
        set_origin(&source, "git@github.com:lea/shop.git");
        assert_eq!(
            remote::origin(&source).await.unwrap().repository,
            "lea/shop"
        );
        base::git(
            &source,
            &[
                "config",
                "remote.origin.pushurl",
                "git@github.com:lea/shop.git",
            ],
        );
        assert_eq!(
            remote::origin(&source).await.unwrap().repository,
            "lea/shop"
        );
        base::git(
            &source,
            &[
                "config",
                "--add",
                "remote.origin.pushurl",
                "/backup",
            ],
        );
        let error = remote::origin(&source).await.unwrap_err().to_string();
        assert!(error.contains("has 2 addresses"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn test_an_address_that_leads_somewhere_else() {
    ensure_person();
    local(async {
        for rule in ["insteadOf", "pushInsteadOf"] {
            let tmp = tempfile::tempdir().unwrap();
            let source = repo(tmp.path());
            set_origin(&source, "git@github.com:lea/shop.git");
            let key = format!("url./elsewhere/.{rule}");
            base::git(&source, &["config", &key, "git@github.com:"]);
            let error = remote::origin(&source).await.unwrap_err().to_string();
            assert!(
                error.contains("not on github") || error.contains("by another one"),
                "{rule}: {error}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn test_an_address_that_leads_somewhere_else_the_second_time() {
    ensure_person();
    local(async {
        let tmp = tempfile::tempdir().unwrap();
        let source = repo(tmp.path());
        set_origin(&source, "git@github.com:lea/shop.git");
        base::git(
            &source,
            &[
                "config",
                "remote.origin.pushurl",
                "git@github.com:lea/shop.git",
            ],
        );
        assert_eq!(
            remote::origin(&source).await.unwrap().repository,
            "lea/shop"
        );
        base::git(
            &source,
            &[
                "config",
                "url./elsewhere/.pushInsteadOf",
                "git@github.com:",
            ],
        );
        let error = remote::origin(&source).await.unwrap_err().to_string();
        assert!(error.contains("by another one"), "{error}");
        base::git(
            &source,
            &["config", "--unset", "url./elsewhere/.pushInsteadOf"],
        );
        base::git(
            &source,
            &["config", "remote.origin.pushurl", "gh:lea/shop.git"],
        );
        base::git(
            &source,
            &["config", "url.git@github.com:.insteadOf", "gh:"],
        );
        assert_eq!(
            remote::origin(&source).await.unwrap().repository,
            "lea/shop"
        );
        base::git(
            &source,
            &[
                "config",
                "url./elsewhere/.insteadOf",
                "git@github.com:",
            ],
        );
        let error = remote::origin(&source).await.unwrap_err().to_string();
        assert!(error.contains("by another one"), "{error}");
        base::git(
            &source,
            &["config", "--add", "remote.origin.pushurl", "/backup"],
        );
        let error = remote::origin(&source).await.unwrap_err().to_string();
        assert!(error.contains("2 addresses"), "{error}");
    })
    .await;
}
