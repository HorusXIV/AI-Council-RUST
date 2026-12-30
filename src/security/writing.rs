//! Python module: `security/writing.py`.
//!
//! Puts a change that an agent wrote as text into an untrusted worktree. Never follows links, so nothing outside of it
//! can be changed, and changes either everything or nothing.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, openat, renameat};
use nix::sys::stat::{Mode, SFlag, fchmod, fstat, fstatat, mkdirat};
use nix::unistd::{UnlinkatFlags, unlinkat};

use crate::compat;
use crate::config::OrderedMap;

pub const MAX_FILE: usize = 5_000_000; // like the limit for files in git, see protected.py

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NotApplied(pub String);

/// The errors of [`apply`]: a refusal by its rules, or an error of the file system.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error(transparent)]
    NotApplied(#[from] NotApplied),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn folder_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC
}

fn errno_io(error: Errno) -> io::Error {
    io::Error::from_raw_os_error(error as i32)
}

fn is_reg_mode(mode: u32) -> bool {
    mode & SFlag::S_IFMT.bits() == SFlag::S_IFREG.bits()
}

fn is_lnk_mode(mode: u32) -> bool {
    mode & SFlag::S_IFMT.bits() == SFlag::S_IFLNK.bits()
}

/// `files`: new contents by path, `None` deletes the file. `edits`: `(path, old, new)`, one after the other; `old` has
/// to be in the file exactly once.
///
/// No process of the worktree may run any more. Whether the task may change these paths is checked before by the form
/// and afterwards by the gate, like every change.
pub fn apply<K, V, M, P, O, N, I>(
    root: &Path,
    files: M,
    edits: I,
) -> Result<(), ApplyError>
where
    K: AsRef<str>,
    V: AsRef<str>,
    M: IntoIterator<Item = (K, Option<V>)>,
    P: AsRef<str>,
    O: AsRef<str>,
    N: AsRef<str>,
    I: IntoIterator<Item = (P, O, N)>,
{
    apply_with_max_file(root, files, edits, MAX_FILE)
}

/// Same as [`apply`] with another size limit, like patching `MAX_FILE` in the reference tests.
#[doc(hidden)]
pub fn apply_with_max_file<K, V, M, P, O, N, I>(
    root: &Path,
    files: M,
    edits: I,
    max_file: usize,
) -> Result<(), ApplyError>
where
    K: AsRef<str>,
    V: AsRef<str>,
    M: IntoIterator<Item = (K, Option<V>)>,
    P: AsRef<str>,
    O: AsRef<str>,
    N: AsRef<str>,
    I: IntoIterator<Item = (P, O, N)>,
{
    let mut ready: OrderedMap<Option<String>> = OrderedMap::new();
    for (path, text) in files {
        ready.insert(path.as_ref().to_string(), text.map(|value| value.as_ref().to_string()));
    }
    for (path, old, new) in edits {
        let path = path.as_ref().to_string();
        let old = old.as_ref().to_string();
        let new = new.as_ref().to_string();
        let text = if ready.contains_key(&path) {
            ready.get(&path).cloned().flatten()
        } else {
            read(root, &path, max_file)?
        };
        let Some(text) = text else {
            return Err(NotApplied(format!(
                "{path}: there is no such text file, so it cannot be edited"
            ))
            .into());
        };
        let found = text.matches(old.as_str()).count();
        if found != 1 {
            let where_ = if found == 0 {
                "is not in the file".to_string()
            } else {
                format!("is in the file {found} times")
            };
            let shown: String = old.chars().take(200).collect();
            return Err(NotApplied(format!(
                "{path}: the old text {where_}; it has to be there exactly once: {}",
                compat::repr_str(&shown)
            ))
            .into());
        }
        let changed = text.replace(old.as_str(), new.as_str());
        match ready.get_mut(&path) {
            Some(slot) => *slot = Some(changed),
            None => {
                ready.insert(path, Some(changed));
            }
        }
    }
    let mut folders: HashSet<String> = HashSet::new();
    for (path, text) in ready.iter() {
        if text.is_some() {
            for (index, ch) in path.char_indices() {
                if ch == '/' {
                    folders.insert(path[..index].to_string());
                }
            }
        }
    }
    let mut both: Vec<String> = folders
        .into_iter()
        .filter(|folder| ready.get(folder).is_some_and(Option::is_some))
        .collect();
    both.sort();
    if let Some(first) = both.first() {
        return Err(NotApplied(format!("{first}: a file and a folder at the same time")).into());
    }
    for (path, text) in ready.iter() {
        if let Some(text) = text {
            if text.len() > max_file {
                return Err(NotApplied(format!("{path}: too big")).into());
            }
        }
        check(root, path, text.is_some())?;
    }
    for (path, text) in ready.iter() {
        if text.is_none() {
            let (at, name) = folder(root, path, false)?;
            unlinkat(at.as_fd(), name.as_str(), UnlinkatFlags::NoRemoveDir).map_err(errno_io)?;
        } else {
            write(root, path, text.as_deref().unwrap_or_default())?;
        }
    }
    Ok(())
}

fn parts(path: &str) -> Result<Vec<&str>, NotApplied> {
    let parts: Vec<&str> = path.split('/').collect();
    let bad = parts
        .iter()
        .any(|part| *part == "" || *part == "." || *part == "..")
        || path.contains('\0')
        || path
            .split('/')
            .any(|part| part.to_lowercase() == ".git");
    if bad {
        return Err(NotApplied(format!(
            "{}: not a path inside of the project",
            compat::repr_str(path)
        )));
    }
    Ok(parts)
}

/// The open folder of a file and the name of the file in it. A link on the way is an OSError.
fn folder(root: &Path, path: &str, make: bool) -> Result<(OwnedFd, String), ApplyError> {
    let parts = parts(path)?;
    let (folders, name) = parts.split_at(parts.len() - 1);
    let name = name[0].to_string();
    let mut at = openat(AT_FDCWD, root, folder_flags(), Mode::empty()).map_err(errno_io)?;
    for part in folders {
        if make {
            match mkdirat(at.as_fd(), *part, Mode::from_bits_truncate(0o777)) {
                Ok(()) => {}
                Err(Errno::EEXIST) => {}
                Err(error) => return Err(errno_io(error).into()),
            }
        }
        let inner = openat(at.as_fd(), *part, folder_flags(), Mode::empty()).map_err(errno_io)?;
        at = inner;
    }
    Ok((at, name))
}

/// That `path` can be written or deleted, before anything is changed.
fn check(root: &Path, path: &str, new: bool) -> Result<(), ApplyError> {
    let parts = parts(path)?;
    for n in 1..parts.len() {
        let probe = format!("{}/x", parts[..n].join("/"));
        match folder(root, &probe, false) {
            Err(ApplyError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                if new {
                    return Ok(());
                }
                return Err(NotApplied(format!("{path}: there is no such file")).into());
            }
            Err(ApplyError::Io(_)) => {
                return Err(NotApplied(format!(
                    "{path}: {} is not a folder",
                    parts[..n].join("/")
                ))
                .into());
            }
            Err(other) => return Err(other),
            Ok(_) => {}
        }
    }
    let (at, name) = folder(root, path, false)?;
    let mode = match fstatat(at.as_fd(), name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => stat.st_mode,
        Err(Errno::ENOENT) => {
            if !new {
                return Err(NotApplied(format!("{path}: there is no such file")).into());
            }
            return Ok(());
        }
        Err(error) => return Err(errno_io(error).into()),
    };
    if !(is_reg_mode(mode) || (is_lnk_mode(mode) && !new)) {
        return Err(NotApplied(format!("{path}: not an ordinary file")).into());
    }
    Ok(())
}

fn read(root: &Path, path: &str, max_file: usize) -> Result<Option<String>, ApplyError> {
    let (at, name) = match folder(root, path, false) {
        Ok(found) => found,
        Err(ApplyError::NotApplied(error)) => return Err(error.into()),
        Err(ApplyError::Io(_)) => return Ok(None),
    };
    let outcome = (|| -> io::Result<Option<String>> {
        // A pipe would block without O_NONBLOCK.
        let flags =
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
        let fd = openat(at.as_fd(), name.as_str(), flags, Mode::empty())?;
        let stat = fstat(fd.as_fd())?;
        if !is_reg_mode(stat.st_mode) {
            return Ok(None);
        }
        let file = File::from(fd);
        let mut limited = file.take((max_file + 1) as u64);
        let mut data = Vec::new();
        limited.read_to_end(&mut data)?;
        Ok(String::from_utf8(data).ok())
    })();
    Ok(outcome.unwrap_or(None))
}

/// Into a new file that takes the place of the old one, with its permissions.
fn write(root: &Path, path: &str, text: &str) -> Result<(), ApplyError> {
    let (at, name) = folder(root, path, true)?;
    let mode = match fstatat(at.as_fd(), name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => stat.st_mode & 0o777,
        Err(Errno::ENOENT) => 0o644,
        Err(error) => return Err(errno_io(error).into()),
    };
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error))?;
    let other: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let other = format!(".{other}");
    let flags = OFlag::O_WRONLY
        | OFlag::O_CREAT
        | OFlag::O_EXCL
        | OFlag::O_NOFOLLOW
        | OFlag::O_CLOEXEC;
    let fd = openat(
        at.as_fd(),
        other.as_str(),
        flags,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(errno_io)?;
    let result = (|| -> io::Result<()> {
        let mut out = File::from(fd);
        out.write_all(text.as_bytes())?;
        fchmod(out.as_fd(), Mode::from_bits_truncate(mode)).map_err(errno_io)?;
        drop(out);
        renameat(at.as_fd(), other.as_str(), at.as_fd(), name.as_str()).map_err(errno_io)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = unlinkat(at.as_fd(), other.as_str(), UnlinkatFlags::NoRemoveDir);
        return Err(error.into());
    }
    Ok(())
}
