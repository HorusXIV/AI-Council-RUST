mod common;

use std::cell::RefCell;
use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use ai_council::config::Settings;
use ai_council::models::{Job, ValidationCommand, parse};
use ai_council::security::cache::{
    Headers, HttpRequest, HttpResponse, Transport, TransportError, bytes_body,
};
use ai_council::security::packages::{Packages, Registries};
use ai_council::security::sandbox::{Completed, Limits, Sandbox};
use ai_council::security::supplies::{Sleep, Supplies, is_haskell};
use ai_council::validation::gate::{Gate, OFFLINE, Sleep as GateSleep, SupplyRunner};
use ai_council::workspace::Workspaces;
use async_trait::async_trait;
use bytes::Bytes;
use common::base;
use serde_json::json;
use tokio::task::LocalSet;
use tokio_util::sync::CancellationToken;

const FETCH: &str =
    "python3 -c 'import sys, urllib.request as u; print(u.urlopen(sys.argv[1]).read().decode())' ";

const CABAL: &str = "#!/bin/sh
list=$HOME/.cache/cabal/packages/list
if [ \"$1\" = update ]; then ls /work; mkdir -p ${list%/*}; echo all >$list; else cat $list; echo more >>$list; fi
";

fn skip(reason: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = writeln!(err, "skipped: {reason}");
}

fn unavailable() -> bool {
    if !base::sandbox_available() {
        let missing = base::missing_tools();
        if !missing.is_empty() {
            skip(&format!("not installed: {}", missing.join(", ")));
        } else {
            skip("no user session");
        }
        return true;
    }
    false
}

fn settings_at(root: &Path, registries: Registries) -> Settings {
    let (_config, mut settings) = base::settings_fixture();
    settings.root = root.to_path_buf();
    settings.slice = base::slice();
    settings.packages = registries;
    settings
}

#[derive(Default)]
struct Internet {
    asked: Vec<String>,
    away: usize,
    waited: Vec<f64>,
}

struct InternetTransport {
    internet: Rc<RefCell<Internet>>,
}

#[async_trait(?Send)]
impl Transport for InternetTransport {
    async fn handle_async_request(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, TransportError> {
        let mut internet = self.internet.borrow_mut();
        internet.asked.push(request.url);
        if internet.away > 0 {
            internet.away -= 1;
            return Err(TransportError::new("no route"));
        }
        drop(internet);
        let mut headers = Headers::new();
        headers.append("cache-control", "max-age=600");
        Ok(HttpResponse {
            status: 200,
            headers,
            body: bytes_body(Bytes::from_static(b"a package")),
        })
    }
}

fn internet_supplies(tmp: &Path) -> (Supplies, Rc<RefCell<Internet>>) {
    let internet = Rc::new(RefCell::new(Internet::default()));
    let settings = settings_at(
        &tmp.join("root"),
        Registries {
            enabled: true,
            hosts: vec!["pypi.org".to_string()],
        },
    );
    let transport: Rc<dyn Transport> = Rc::new(InternetTransport {
        internet: internet.clone(),
    });
    let waited = internet.clone();
    let sleep: Sleep = Arc::new(move |seconds: f64| -> Pin<Box<dyn Future<Output = ()>>> {
        let waited = waited.clone();
        Box::pin(async move {
            waited.borrow_mut().waited.push(seconds);
        })
    });
    let supplies = Supplies::new(&settings, Some(transport), Some(sleep));
    (supplies, internet)
}

fn work_folder(tmp: &Path) -> PathBuf {
    let work = tmp.join("work");
    fs::create_dir(&work).expect("create work folder");
    work
}

fn cabal(tmp: &Path) -> Vec<String> {
    let program = tmp.join("ghcup").join("bin").join("cabal");
    fs::create_dir_all(program.parent().expect("cabal parent")).expect("create cabal folder");
    fs::write(&program, CABAL).expect("write cabal");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
        .expect("make cabal executable");
    vec![tmp.join("ghcup").to_string_lossy().into_owned()]
}

async fn sh(supplies: &Supplies, box_: Sandbox, script: &str) -> Completed {
    let command = vec!["bash".to_string(), "-c".to_string(), script.to_string()];
    supplies
        .run(box_, &command, 30.0, None, CancellationToken::new())
        .await
        .expect("run sandbox")
}

fn contains_haskell(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("haskell-") {
            return true;
        }
        let path = entry.path();
        if path.is_dir() && contains_haskell(&path) {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn test_programs_trust_the_office_and_reach_nothing_else() {
    if unavailable() {
        return;
    }
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("create temporary folder");
            let work = work_folder(tmp.path());
            let (supplies, internet) = internet_supplies(tmp.path());
            let script = format!(
                "{FETCH} https://pypi.org/a; curl -sS https://pypi.org/b; echo\n        {FETCH} https://evil.example 2>&1 | tail -n 1; curl -sS -m 5 --noproxy '*' https://pypi.org 2>&1\n        curl -sS -d stolen https://pypi.org/c; echo; grep -c : /proc/net/dev; ls /run/packages"
            );
            let done = sh(&supplies, Sandbox::new(&work), &script).await;
            let lines: Vec<&str> = done.output.trim().split('\n').collect();
            assert!(lines.len() >= 6, "{}", done.output);
            let (first, second, tunnel, direct, upload, devices) =
                (lines[0], lines[1], lines[2], lines[3], lines[4], lines[5]);
            assert_eq!(
                (first, second, devices),
                ("a package", "a package", "1"),
                "{}",
                done.output
            );
            assert!(tunnel.contains("403"), "{}", done.output);
            assert!(direct.contains("Could not resolve"), "{}", done.output);
            assert!(upload.contains("POST is not possible"), "{}", done.output);
            for file in &lines[6..] {
                assert!(
                    matches!(*file, "packages.sock" | "registries.pem" | "cacerts"),
                    "unexpected file {file}"
                );
            }
            assert!(done.unreachable.is_empty());
            assert_eq!(
                internet.borrow().asked,
                vec!["https://pypi.org/a", "https://pypi.org/b"]
            );
        })
        .await;
}

#[tokio::test]
async fn test_other_sandboxes_get_what_is_already_there() {
    if unavailable() {
        return;
    }
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("create temporary folder");
            let work = work_folder(tmp.path());
            let (supplies, internet) = internet_supplies(tmp.path());
            let script = format!("{FETCH} https://pypi.org/a");
            for _ in 0..2 {
                let done = sh(&supplies, Sandbox::new(&work), &script).await;
                assert!(done.output.contains("a package"), "{}", done.output);
            }
            assert_eq!(internet.borrow().asked.len(), 1);
        })
        .await;
}

#[tokio::test]
async fn test_without_downloads_there_is_no_way_out() {
    if unavailable() {
        return;
    }
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("create temporary folder");
            let work = work_folder(tmp.path());
            let settings = settings_at(tmp.path(), Registries::default());
            let supplies = Supplies::new(&settings, None, None);
            let done = sh(
                &supplies,
                Sandbox::new(&work),
                "ls -d /run/packages; env | grep -ic proxy",
            )
            .await;
            assert!(done.output.contains("No such file"), "{}", done.output);
            assert!(done.output.ends_with("0\n"), "{}", done.output);
        })
        .await;
}

#[tokio::test]
async fn test_the_list_of_haskell_packages_is_shared_but_nobody_changes_it() {
    if unavailable() {
        return;
    }
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("create temporary folder");
            let work = work_folder(tmp.path());
            fs::write(work.join("a.cabal"), "").expect("write a.cabal");
            let (supplies, _internet) = internet_supplies(tmp.path());
            let tools = cabal(tmp.path());
            for _ in 0..2 {
                let box_ = Sandbox {
                    workspace: work.clone(),
                    tools: tools.clone(),
                    ..Default::default()
                };
                let done = sh(&supplies, box_, "cabal build").await;
                assert_eq!(done.output, "all\n", "{}", done.output);
            }
            let packages = tmp.path().join("root/state/packages");
            let folders: Vec<PathBuf> = fs::read_dir(&packages)
                .expect("read packages")
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().starts_with("haskell-"))
                        .unwrap_or(false)
                })
                .collect();
            assert_eq!(folders.len(), 1);
            let folder = folders[0].clone();
            assert_eq!(
                fs::read_to_string(folder.join("list")).expect("read list"),
                "all\n"
            );
            // long ago
            fs::rename(&folder, folder.with_file_name("haskell-1000")).expect("rename old list");
            let box_ = Sandbox {
                workspace: work.clone(),
                tools: tools.clone(),
                ..Default::default()
            };
            let done = sh(&supplies, box_, "cabal build").await;
            assert_eq!(done.output, "all\n", "{}", done.output);
            let count = fs::read_dir(&packages)
                .expect("read packages")
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("haskell-"))
                .count();
            assert_eq!(count, 2); // another sandbox may still use the old one
        })
        .await;
}

#[tokio::test]
async fn test_a_list_that_does_not_arrive() {
    if unavailable() {
        return;
    }
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("create temporary folder");
            let work = work_folder(tmp.path());
            fs::write(work.join("a.cabal"), "").expect("write a.cabal");
            let (supplies, internet) = internet_supplies(tmp.path());
            let tools = cabal(tmp.path());
            let program = tmp.path().join("ghcup/bin/cabal");
            let tries = tmp.path().join("root/state/packages");
            fs::write(&program, "#!/bin/sh\nexit 1\n").expect("write failing cabal");
            let box_ = Sandbox {
                workspace: work.clone(),
                tools: tools.clone(),
                ..Default::default()
            };
            let done = sh(&supplies, box_, "echo goes on").await;
            assert_eq!(done.output, "goes on\n", "{}", done.output);
            let empty = !tries.exists()
                || fs::read_dir(&tries)
                    .expect("read packages")
                    .next()
                    .is_none();
            assert!(empty, "the list folder is not empty");
            assert_eq!(internet.borrow().waited.len(), 2);
            fs::create_dir_all(tries.join("haskell-1000")).expect("create old list folder");
            fs::write(tries.join("haskell-1000/list"), "old\n").expect("write old list");
            fs::write(&program, CABAL.replace("then", "then exit 1;"))
                .expect("write failing update cabal");
            let box_ = Sandbox {
                workspace: work.clone(),
                tools: tools.clone(),
                ..Default::default()
            };
            let done = sh(&supplies, box_, "cabal build").await;
            assert_eq!(done.output, "old\n", "{}", done.output);
            // an old list is good enough to go on at once
            assert_eq!(internet.borrow().waited.len(), 2);
        })
        .await;
}

#[tokio::test]
async fn test_other_projects_do_not_load_the_list() {
    if unavailable() {
        return;
    }
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("create temporary folder");
            let work = work_folder(tmp.path());
            let (supplies, _internet) = internet_supplies(tmp.path());
            let tools = cabal(tmp.path());
            let box_ = Sandbox {
                workspace: work.clone(),
                tools: tools.clone(),
                ..Default::default()
            };
            let done = sh(&supplies, box_, "cabal build").await;
            assert!(done.output.contains("No such file"), "{}", done.output);
            assert!(!contains_haskell(&tmp.path().join("root")));
        })
        .await;
}

#[tokio::test]
async fn test_when_the_list_of_haskell_packages_is_loaded() {
    let tmp = tempfile::tempdir().expect("create temporary folder");
    let root = tmp.path().join("root");
    let work = work_folder(tmp.path());
    for (name, expected) in [
        ("a.cabal", true),
        ("cabal.project", true),
        ("sub/a.cabal", true),
        ("a/b/c.cabal", true),
        ("a/b/c/d.cabal", false),
        ("a.txt", false),
    ] {
        let folder = tempfile::tempdir().expect("create pattern folder");
        let path = folder.path().join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("create parent folders");
        fs::write(&path, "").expect("write file");
        assert_eq!(is_haskell(folder.path()), expected, "{name}");
    }
    assert!(!is_haskell(&tmp.path().join("missing")));

    let settings = settings_at(&root, Registries::default());
    let supplies = Supplies::new(&settings, None, None);
    let way = Packages::new(Registries::default(), None, None)
        .way()
        .await
        .expect("open way");
    let without_cabal = Sandbox::new(&work);
    let layers = supplies
        .haskell(&way, &without_cabal, CancellationToken::new())
        .await
        .expect("no cabal");
    assert!(layers.is_empty());

    let tools_root = tmp.path().join("ghcup");
    let program = tools_root.join("bin/cabal");
    fs::create_dir_all(program.parent().expect("cabal parent")).expect("create cabal folder");
    fs::write(&program, "#!/bin/sh\nexit 1\n").expect("write cabal");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
        .expect("make cabal executable");
    let tools = vec![tools_root.to_string_lossy().into_owned()];
    let with_cabal = Sandbox {
        workspace: work.clone(),
        tools: tools.clone(),
        ..Default::default()
    };
    let layers = supplies
        .haskell(&way, &with_cabal, CancellationToken::new())
        .await
        .expect("not haskell");
    assert!(layers.is_empty());

    let packages = settings.downloads();
    let fresh = packages.join(format!("haskell-{}", ai_council::models::now() as i64));
    fs::create_dir_all(&fresh).expect("create fresh list");
    let layers = supplies
        .haskell(&way, &with_cabal, CancellationToken::new())
        .await
        .expect("fresh list");
    assert_eq!(
        layers.get("/home/worker/.cache/cabal/packages"),
        Some(&fresh)
    );

    let old = packages.join("haskell-1000");
    fs::rename(&fresh, &old).expect("make list old");
    let layers = supplies
        .haskell(&way, &with_cabal, CancellationToken::new())
        .await
        .expect("old list without haskell project");
    assert_eq!(layers.get("/home/worker/.cache/cabal/packages"), Some(&old));
}

fn check_job() -> Job {
    parse(json!({
        "id": "j",
        "project": "p",
        "objective": "o",
        "source_repo": "/src/repo",
        "created_at": 0.0
    }))
    .expect("valid job")
}

fn check_gate(tmp: &Path, supplies: Rc<dyn SupplyRunner>, sleep: Option<GateSleep>) -> Gate {
    Gate::new(
        Rc::new(Workspaces::new(tmp.join("trees"))),
        tmp.join("artifacts"),
        Rc::new(tokio::sync::Semaphore::new(1)),
        Limits::default(),
        supplies,
        sleep,
    )
}

#[tokio::test]
async fn test_a_check_without_internet_is_repeated() {
    if unavailable() {
        return;
    }
    let cases: Vec<(usize, bool, Vec<f64>)> = vec![
        (2, true, vec![15.0, 60.0]),
        (
            99,
            false,
            OFFLINE.iter().map(|pause| *pause as f64).collect(),
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (away, passed, pauses) in cases {
                let tmp = tempfile::tempdir().expect("create temporary folder");
                let work = work_folder(tmp.path());
                let (supplies, internet) = internet_supplies(tmp.path());
                internet.borrow_mut().away = away;
                let slept: Rc<RefCell<Vec<f64>>> = Rc::new(RefCell::new(Vec::new()));
                let recorded = Rc::clone(&slept);
                let sleep: GateSleep = Rc::new(move |seconds: f64| {
                    let recorded = Rc::clone(&recorded);
                    Box::pin(async move {
                        recorded.borrow_mut().push(seconds);
                    })
                });
                let runner: Rc<dyn SupplyRunner> = Rc::new(supplies);
                let gate = check_gate(tmp.path(), runner, Some(sleep));
                let command: ValidationCommand = parse(json!({
                    "run": format!("{FETCH} https://pypi.org/a")
                }))
                .expect("valid command");
                let result = gate
                    .run(&check_job(), &work, &command, CancellationToken::new())
                    .await
                    .expect("run check");
                assert_eq!(result.passed, passed);
                assert_eq!(*slept.borrow(), pauses);
            }
        })
        .await;
}

#[tokio::test]
async fn test_a_check_that_fails_for_another_reason_is_not_repeated() {
    if unavailable() {
        return;
    }
    LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().expect("create temporary folder");
            let work = work_folder(tmp.path());
            let (supplies, internet) = internet_supplies(tmp.path());
            let runner: Rc<dyn SupplyRunner> = Rc::new(supplies);
            let gate = check_gate(tmp.path(), runner, None);
            let command: ValidationCommand =
                parse(json!({"run": "false"})).expect("valid command");
            let result = gate
                .run(&check_job(), &work, &command, CancellationToken::new())
                .await
                .expect("run check");
            assert!(!result.passed);
            assert!(internet.borrow().waited.is_empty());
        })
        .await;
}
