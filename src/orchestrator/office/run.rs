//! Office lifetime, wakeups and background work.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use futures_util::FutureExt;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixDatagram;
use tokio::sync::Notify;

use super::{AlreadyRunning, OfficeError, Orchestrator};
use crate::models::{Task, now};
use crate::workspace::{Shown, Workspaces};

/// Acquire this before recovery. Never unlink the lock file, since another
/// process could then acquire a lock on a different inode.
pub struct OfficeLock {
    _file: Flock<File>,
    socket_path: PathBuf,
}

impl OfficeLock {
    pub fn acquire(root: &Path) -> Result<Self, OfficeError> {
        let state = root.join("state");
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(state.join("orchestrator.lock"))?;
        let lock = match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => lock,
            Err((_, Errno::EAGAIN)) => return Err(AlreadyRunning.into()),
            Err((_, error)) => return Err(io::Error::from(error).into()),
        };
        Ok(Self {
            _file: lock,
            socket_path: state.join("wake.sock"),
        })
    }

    /// Bind only after recovery. The listener owns the lock until it closes.
    pub fn listen(self) -> Result<Listener, OfficeError> {
        match fs::symlink_metadata(&self.socket_path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                fs::remove_file(&self.socket_path)?;
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a socket", self.socket_path.display()),
                ).into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let socket = UnixDatagram::bind(&self.socket_path)?;
        let metadata = fs::symlink_metadata(&self.socket_path)?;
        Ok(Listener {
            socket,
            identity: (metadata.dev(), metadata.ino()),
            lock: self,
        })
    }
}

pub struct Listener {
    socket: UnixDatagram,
    identity: (u64, u64),
    lock: OfficeLock,
}

impl Listener {
    /// An in-process notification, a datagram or the next scheduled event
    /// can each bring the next round forward.
    pub async fn sleep(
        &self,
        wake: &Notify,
        tick: f64,
        next_event_at: Option<f64>,
    ) -> Result<(), OfficeError> {
        let seconds = next_event_at
            .map(|at| tick.min((at - now()).max(0.01)))
            .unwrap_or(tick);
        let delay = Duration::try_from_secs_f64(seconds)
            .map_err(|error| OfficeError::Invalid(error.to_string()))?;
        let mut packet = [0u8; 16];
        tokio::select! {
            _ = wake.notified() => {}
            result = self.socket.recv(&mut packet) => { result?; }
            _ = tokio::time::sleep(delay) => {}
        }
        Ok(())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let path = &self.lock.socket_path;
        match fs::symlink_metadata(path) {
            Ok(metadata) if (metadata.dev(), metadata.ino()) == self.identity => {
                if let Err(error) = fs::remove_file(path) {
                    if error.kind() != io::ErrorKind::NotFound {
                        log::error!("removing {}: {error}", path.display());
                    }
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => log::error!("checking {}: {error}", path.display()),
        }
    }
}

/// Keep a panic in one local future on the same error path as an ordinary
/// failure, preserving its message for the task record.
pub async fn isolate<T>(
    step: impl Future<Output = Result<T, OfficeError>>,
) -> Result<T, OfficeError> {
    match AssertUnwindSafe(step).catch_unwind().await {
        Ok(result) => result,
        Err(payload) => {
            let message = payload.downcast_ref::<String>().map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("panic without a message");
            Err(OfficeError::Invalid(message.to_owned()))
        }
    }
}

impl Orchestrator {
    pub fn stop(&self) {
        self.stopping.set(true);
        self.wake();
    }

    /// Schedule at most one delivery or pull request step for a job.
    pub fn for_job<F>(self: &Rc<Self>, job_id: &str, step: F)
    where
        F: Future<Output = Result<(), OfficeError>> + 'static,
    {
        if self.following.borrow().contains_key(job_id) {
            return;
        }
        struct Cleanup {
            office: Rc<Orchestrator>,
            id: String,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.office.following.borrow_mut().remove(&self.id);
                self.office.wake();
            }
        }
        let cleanup = Cleanup {
            office: Rc::clone(self),
            id: job_id.to_owned(),
        };
        let handle = tokio::task::spawn_local(async move {
            let cleanup = cleanup;
            if let Err(error) = isolate(step).await {
                log::error!("following up on job {}: {error}", cleanup.id);
            }
        });
        self.following.borrow_mut().insert(job_id.to_owned(), handle);
    }

    pub async fn change(&self, task: &Task) -> Result<Shown, OfficeError> {
        let integration = Workspaces::branch(&task.job_id, None);
        let branch = Workspaces::branch(&task.job_id, Some(&task.id));
        Ok(self.workspaces.shown(&task.job_id, &integration, &branch).await?)
    }
}
