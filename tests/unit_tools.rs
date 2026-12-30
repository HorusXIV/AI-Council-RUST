use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use ai_council::security::tools::{ToolsRefused, check_tools, search_path, toolchains};

fn home_fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("me");
    for name in [
        "p/.venv/bin",
        ".cargo/bin",
        ".rustup",
        ".ssh",
        ".config/x",
        ".claude",
        ".local/share/uv",
    ] {
        fs::create_dir_all(home.join(name)).unwrap();
    }
    (tmp, home)
}

#[test]
fn test_toolchains_are_fine() {
    let (_tmp, home) = home_fixture();
    for name in ["p/.venv", ".cargo/bin", ".rustup", ".local/share/uv"] {
        let wanted = home.join(name);
        assert_eq!(check_tools(&wanted, Some(&home)).unwrap(), wanted);
    }
}

#[test]
fn test_private_folders_and_their_parents_are_refused() {
    let (_tmp, home) = home_fixture();
    for name in [
        ".",
        "..",
        ".ssh",
        ".config/x",
        ".claude",
        ".cargo",
        ".local",
        "p/none",
    ] {
        let error = check_tools(&home.join(name), Some(&home)).unwrap_err();
        assert!(matches!(error, ToolsRefused(_)), "{name}: {error}");
    }
}

#[test]
fn test_system_folders_are_refused() {
    let (_tmp, home) = home_fixture();
    for name in ["/", "/etc", "/etc/ssl", "/var/lib", "/proc"] {
        let error = check_tools(Path::new(name), Some(&home)).unwrap_err();
        assert!(matches!(error, ToolsRefused(_)), "{name}: {error}");
    }
}

#[test]
fn test_a_link_does_not_help() {
    let (_tmp, home) = home_fixture();
    symlink(home.join(".ssh"), home.join("p/tools")).unwrap();
    let error = check_tools(&home.join("p/tools"), Some(&home)).unwrap_err();
    assert!(matches!(error, ToolsRefused(_)), "{error}");
}

#[test]
fn test_search_path_prefers_bin() {
    let (_tmp, home) = home_fixture();
    let text = home.display().to_string();
    let found = search_path(vec![
        format!("{text}/p/.venv"),
        format!("{text}/.rustup"),
    ]);
    assert_eq!(
        found,
        vec![format!("{text}/p/.venv/bin"), format!("{text}/.rustup")]
    );
}

fn toolchains_home() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    for name in [
        "stable-x86_64-unknown-linux-gnu",
        "1.80-x86_64-unknown-linux-gnu",
    ] {
        let cargo = home.join(".rustup/toolchains").join(name).join("bin/cargo");
        fs::create_dir_all(cargo.parent().unwrap()).unwrap();
        fs::write(&cargo, "").unwrap();
    }
    fs::write(
        home.join(".rustup/settings.toml"),
        "default_toolchain = \"stable-x86_64-unknown-linux-gnu\"\n",
    )
    .unwrap();
    fs::create_dir_all(home.join(".ghcup/bin")).unwrap();
    fs::create_dir_all(home.join(".local/bin")).unwrap();
    fs::write(home.join(".local/bin/uv"), "").unwrap();
    fs::create_dir_all(tmp.path().join("project")).unwrap();
    (tmp, home)
}

#[test]
fn test_empty_home_has_no_toolchains() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir(&home).unwrap();
    assert!(toolchains(tmp.path(), Some(&home)).is_empty());
}

#[test]
fn test_rust_haskell_and_uv_are_found() {
    let (tmp, home) = toolchains_home();
    let project = tmp.path().join("project");
    assert_eq!(
        toolchains(&project, Some(&home)),
        vec![
            home.join(".rustup/toolchains/stable-x86_64-unknown-linux-gnu"),
            home.join(".ghcup"),
            home.join(".local/bin/uv"),
        ]
    );
}

#[test]
fn test_project_chooses_its_rust_toolchain() {
    for (name, text, toolchain) in [
        (
            "rust-toolchain.toml",
            "[toolchain]\nchannel = \"1.80\"\n",
            "1.80-x86_64-unknown-linux-gnu",
        ),
        ("rust-toolchain", "1.80\n", "1.80-x86_64-unknown-linux-gnu"),
        (
            "rust-toolchain",
            "1.81\n",
            "stable-x86_64-unknown-linux-gnu",
        ),
        (
            "rust-toolchain.toml",
            "[toolchain]\nchannel = \"1.80\n",
            "stable-x86_64-unknown-linux-gnu",
        ),
        ("rust-toolchain", "1.8\n", "stable-x86_64-unknown-linux-gnu"),
    ] {
        let (tmp, home) = toolchains_home();
        let project = tmp.path().join("project");
        fs::write(project.join(name), text).unwrap();
        assert_eq!(
            toolchains(&project, Some(&home))[0],
            home.join(".rustup/toolchains").join(toolchain)
        );
    }
}

#[test]
fn test_uv_as_a_symlink_is_not_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    fs::create_dir_all(base.join(".local/bin")).unwrap();
    fs::write(base.join("uv"), "").unwrap();
    symlink(base.join("uv"), base.join(".local/bin/uv")).unwrap();
    assert!(toolchains(base, Some(base)).is_empty());
}

#[test]
fn test_cargo_is_never_a_toolchain() {
    let (tmp, home) = toolchains_home();
    let credentials = home.join(".cargo/credentials.toml");
    fs::create_dir_all(credentials.parent().unwrap()).unwrap();
    fs::write(&credentials, "").unwrap();
    let project = tmp.path().join("project");
    let found = toolchains(&project, Some(&home));
    assert!(
        found
            .iter()
            .all(|path| path.components().all(|part| part.as_os_str() != OsStr::new(".cargo")))
    );
}

#[test]
fn test_search_path_of_a_single_file_gives_its_folder_once() {
    let tmp = tempfile::tempdir().unwrap();
    let uv = tmp.path().join("bin/uv");
    fs::create_dir_all(uv.parent().unwrap()).unwrap();
    fs::write(&uv, "").unwrap();
    let pip = uv.parent().unwrap().join("pip");
    fs::write(&pip, "").unwrap();
    let found = search_path(vec![
        uv.to_string_lossy().to_string(),
        pip.to_string_lossy().to_string(),
    ]);
    assert_eq!(
        found,
        vec![uv.parent().unwrap().to_string_lossy().to_string()]
    );
}
