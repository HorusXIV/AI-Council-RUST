//! Python module: `orchestrator/awake.py`.
//!
//! Keeps this computer from falling asleep by itself while agents work. Closing the lid or suspending it by hand still
//! works, and on battery nothing is kept.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Stdio;

use tokio::process::{Child, Command};

pub const HOLD: &[&str] = &[
    "systemd-inhibit",
    "--what=idle",
    "--mode=block",
    "--who=AI-Council",
    "--why=agents are working",
    "cat",
];

/// Also if it has no battery, or does not say.
pub fn on_mains(supplies: &Path) -> io::Result<bool> {
    let mut found = Vec::new();
    let entries = match fs::read_dir(supplies) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let supply = entry.path();
        if is_mains(&supply) {
            found.push(fs::read_to_string(supply.join("online"))?.trim().to_string());
        }
    }
    Ok(found.is_empty() || found.iter().any(|value| value == "1"))
}

fn is_mains(supply: &Path) -> bool {
    match fs::read_to_string(supply.join("type")) {
        Ok(kind) => {
            kind.trim() == "Mains" && supply.join("online").exists()
        }
        Err(_) => false,
    }
}

struct Holder {
    child: Child,
    returncode: Option<i32>,
}

/// The lock is held by a program that waits for the end of its input, so it goes away with this process, however
/// that ends.
pub struct Awake {
    holder: RefCell<Option<Holder>>,
    pub possible: bool,
    pub hold: Vec<String>,
}

impl Default for Awake {
    fn default() -> Self {
        Self::new()
    }
}

impl Awake {
    pub fn new() -> Self {
        Awake {
            holder: RefCell::new(None),
            possible: true,
            hold: HOLD.iter().map(|part| (*part).to_string()).collect(),
        }
    }

    pub fn held(&self) -> bool {
        let mut slot = self.holder.borrow_mut();
        match slot.as_mut() {
            Some(holder) => {
                if holder.returncode.is_none() {
                    if let Ok(Some(status)) = holder.child.try_wait() {
                        holder.returncode = Some(exit_code(status));
                    }
                }
                holder.returncode.is_none()
            }
            None => false,
        }
    }

    /// Take or release the lock. A computer without systemd-inhibit just goes on without it.
    pub async fn keep(&mut self, wanted: bool) -> io::Result<()> {
        let ended = {
            let mut slot = self.holder.borrow_mut();
            let failed = match slot.as_mut() {
                Some(holder) => {
                    if holder.returncode.is_none() {
                        if let Ok(Some(status)) = holder.child.try_wait() {
                            holder.returncode = Some(exit_code(status));
                        }
                    }
                    holder.returncode.is_some()
                }
                None => false,
            };
            if failed {
                let holder = slot.take().expect("failed holder");
                Some(holder.returncode.unwrap_or(-1))
            } else {
                None
            }
        };
        if let Some(code) = ended {
            log::warn!(
                "this computer cannot be kept awake: systemd-inhibit ended with {code}"
            );
            self.possible = false;
        }
        if wanted && self.possible && self.holder.borrow().is_none() {
            let mut command = Command::new(&self.hold[0]);
            command
                .args(&self.hold[1..])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // SAFETY: only async-signal-safe calls (setsid) happen between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    if nix::libc::setsid() == -1 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            match command.spawn() {
                Ok(child) => {
                    *self.holder.borrow_mut() = Some(Holder {
                        child,
                        returncode: None,
                    });
                }
                Err(error) => {
                    log::warn!("this computer cannot be kept awake: {error}");
                    self.possible = false;
                }
            }
        } else if !wanted && self.holder.borrow().is_some() {
            let mut holder = self.holder.borrow_mut().take().expect("holder");
            if let Some(stdin) = holder.child.stdin.take() {
                drop(stdin);
            }
            holder.child.wait().await?;
        }
        Ok(())
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|signal| -signal))
        .unwrap_or(-1)
}
