//! Python module: `security/reading.py`.
//!
//! Quotes files of an untrusted checkout for agents without file access. Never follows links out of it.

use std::collections::HashSet;
use std::ffi::CStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::path::{Component, Path, PathBuf};

use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, openat};
use nix::sys::stat::{Mode, SFlag, fstat, fstatat};

use crate::compat;
use crate::security::protected::{SECRET_FILES, has_key, matches};

pub const MAX_LISTED: usize = 600;
pub const MAX_FILE: usize = 60_000;
pub const MAX_AT_ONCE: usize = 40;

pub trait OptionalText {
    fn optional_text(self) -> Option<String>;
}

impl OptionalText for &str {
    fn optional_text(self) -> Option<String> {
        Some(self.to_string())
    }
}

impl OptionalText for String {
    fn optional_text(self) -> Option<String> {
        Some(self)
    }
}

impl OptionalText for &String {
    fn optional_text(self) -> Option<String> {
        Some(self.clone())
    }
}

impl OptionalText for Option<&str> {
    fn optional_text(self) -> Option<String> {
        self.map(str::to_string)
    }
}

pub struct Reader {
    pub root: PathBuf,
    pub left: usize,
    pub prefix: String,
    quoted: HashSet<String>,
}

impl Reader {
    /// `budget`: characters that all quotes together may have. `prefix`: prepended to displayed file names.
    pub fn new<R: AsRef<Path>, P: OptionalText>(root: R, budget: usize, prefix: P) -> Self {
        Reader {
            root: resolve_path(root.as_ref()),
            left: budget,
            prefix: prefix.optional_text().unwrap_or_default(),
            quoted: HashSet::new(),
        }
    }

    /// All files that may be shown.
    pub fn names(&self) -> Vec<String> {
        let mut found = Vec::new();
        if let Ok(root) = open_root_dir(&self.root) {
            walk_names(root, &mut found);
        }
        found
            .into_iter()
            .filter(|name| {
                name.chars().all(compat::is_printable)
                    && matches(name.as_str(), SECRET_FILES.iter().copied()).is_none()
                    && !has_key(name)
            })
            .collect()
    }

    pub fn listing<T: OptionalText>(&self, title: T) -> String {
        let names: Vec<String> = self
            .names()
            .into_iter()
            .map(|name| format!("{}{}", self.prefix, name))
            .collect();
        if names.is_empty() {
            return String::new();
        }
        let more = if names.len() > MAX_LISTED {
            format!("\n[and {} more]", names.len() - MAX_LISTED)
        } else {
            String::new()
        };
        let title = title
            .optional_text()
            .unwrap_or_else(|| "Files of the project:".to_string());
        format!(
            "{title}\n{}{more}",
            names[..names.len().min(MAX_LISTED)].join("\n")
        )
    }

    /// The files that were not quoted before, each with its name or the reason why it is not shown.
    pub fn quote<S, I>(&mut self, paths: I) -> String
    where
        S: AsRef<str>,
        I: IntoIterator<Item = S>,
    {
        self.quote_with_hook(paths, &mut |_, _| {})
    }

    /// Same as [`Reader::quote`], with a hook around every folder step. Meant for tests that swap a part while it is read.
    #[doc(hidden)]
    pub fn quote_with_hook<S, I, F>(&mut self, paths: I, hook: &mut F) -> String
    where
        S: AsRef<str>,
        I: IntoIterator<Item = S>,
        F: FnMut(&str, bool),
    {
        let mut seen = HashSet::new();
        let mut new = Vec::new();
        for path in paths {
            let plain = plain(path.as_ref());
            if seen.insert(plain.clone()) && !self.quoted.contains(&plain) {
                new.push(plain);
            }
        }
        let at_once = new.len().min(MAX_AT_ONCE);
        let now: Vec<String> = new[..at_once].to_vec();
        let later = &new[at_once..];
        for name in &now {
            self.quoted.insert(name.clone());
        }
        let mut parts: Vec<String> = Vec::new();
        for name in &now {
            parts.push(self.one(name, hook));
        }
        if !later.is_empty() {
            parts.push(format!(
                "[{} more were asked for; only {} at a time]",
                later.len(),
                MAX_AT_ONCE
            ));
        }
        parts.join("\n\n")
    }

    fn one<F>(&mut self, name: &str, hook: &mut F) -> String
    where
        F: FnMut(&str, bool),
    {
        let label = format!("{}{}", self.prefix, name);
        let (text, problem) = self.read(name, hook);
        if !problem.is_empty() {
            return format!("File {}: [{}]", compat::repr_str(&label), problem);
        }
        let total = text.chars().count();
        let keep = MAX_FILE.min(self.left).min(total);
        let shown: String = text.chars().take(keep).collect();
        let shown_len = shown.chars().count();
        self.left -= shown_len;
        let cut = if shown_len == total {
            String::new()
        } else {
            format!("\n[cut after {shown_len} characters]")
        };
        let fence = "`".repeat(fence_length(&shown));
        format!("File {label}:\n{fence}\n{shown}{cut}\n{fence}")
    }

    fn read<F>(&self, name: &str, hook: &mut F) -> (String, String)
    where
        F: FnMut(&str, bool),
    {
        if self.left == 0 {
            return (
                String::new(),
                "not shown, there is no room for more files".to_string(),
            );
        }
        if matches(name, SECRET_FILES.iter().copied()).is_some() || has_git(name) {
            return (
                String::new(),
                "not shown, it can contain secrets".to_string(),
            );
        }
        let file = match open_inside_with(&self.root, name, hook) {
            Ok(file) => file,
            Err(_) => return (String::new(), "there is no such file".to_string()),
        };
        let mut data = Vec::new();
        if file
            .take((4 * MAX_FILE) as u64)
            .read_to_end(&mut data)
            .is_err()
        {
            return (String::new(), "there is no such file".to_string());
        }
        if data.contains(&0) {
            return (String::new(), "not a text file".to_string());
        }
        let text = String::from_utf8_lossy(&data).into_owned();
        if has_key(&text) {
            (
                String::new(),
                "not shown, it contains a key".to_string(),
            )
        } else {
            (text, String::new())
        }
    }
}

fn resolve_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(found) = fs::canonicalize(&absolute) {
        return found;
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                match fs::canonicalize(&candidate) {
                    Ok(found) => resolved = found,
                    Err(_) => resolved.push(part),
                }
            }
        }
    }
    if resolved.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        resolved
    }
}

fn walk_names(root: OwnedFd, found: &mut Vec<String>) {
    let mut stack: Vec<(OwnedFd, String, Vec<String>)> = Vec::new();
    if let Some(frame) = names_frame(root, "", found) {
        stack.push(frame);
    }
    while let Some(mut frame) = stack.pop() {
        let Some(dir) = frame.2.pop() else {
            continue;
        };
        let child_relative = if frame.1.is_empty() {
            dir.clone()
        } else {
            format!("{}/{dir}", frame.1)
        };
        let Ok(child) = open_child_dir(frame.0.as_fd(), &dir) else {
            stack.push(frame);
            continue;
        };
        stack.push(frame);
        if let Some(child_frame) = names_frame(child, &child_relative, found) {
            stack.push(child_frame);
        }
    }
}

fn names_frame(
    fd: OwnedFd,
    relative: &str,
    found: &mut Vec<String>,
) -> Option<(OwnedFd, String, Vec<String>)> {
    let entries = read_entries(fd.as_fd()).ok()?;
    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    for entry in entries {
        if entry.is_dir {
            dirs.push(entry.name);
        } else {
            files.push(entry.name);
        }
    }
    dirs.retain(|name| name != ".git");
    dirs.sort();
    dirs.reverse();
    files.sort();
    for file in files {
        if file == ".git" {
            continue;
        }
        let name = if relative.is_empty() {
            file
        } else {
            format!("{relative}/{file}")
        };
        found.push(name);
    }
    Some((fd, relative.to_string(), dirs))
}

pub(crate) struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

fn type_bits(mode: u32) -> u32 {
    mode & SFlag::S_IFMT.bits()
}

fn is_dir_mode(mode: u32) -> bool {
    type_bits(mode) == SFlag::S_IFDIR.bits()
}

fn is_reg_mode(mode: u32) -> bool {
    type_bits(mode) == SFlag::S_IFREG.bits()
}

fn dir_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK | OFlag::O_DIRECTORY
}

fn file_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK
}

pub(crate) fn open_root_dir(path: &Path) -> io::Result<OwnedFd> {
    openat(AT_FDCWD, path, dir_flags(), Mode::empty()).map_err(errno_io)
}

pub(crate) fn open_child_dir(parent: BorrowedFd, name: &str) -> io::Result<OwnedFd> {
    let before = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(errno_io)?;
    if !is_dir_mode(before.st_mode) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a folder"));
    }
    let child: OwnedFd = openat(parent, name, dir_flags(), Mode::empty()).map_err(errno_io)?;
    let after = fstat(child.as_fd()).map_err(errno_io)?;
    if before.st_dev != after.st_dev || before.st_ino != after.st_ino {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "folder changed while walking",
        ));
    }
    Ok(child)
}

struct DirStream(*mut nix::libc::DIR);

impl Drop for DirStream {
    fn drop(&mut self) {
        unsafe {
            nix::libc::closedir(self.0);
        }
    }
}

pub(crate) fn read_entries(fd: BorrowedFd) -> io::Result<Vec<DirEntry>> {
    let copy = openat(fd, ".", dir_flags(), Mode::empty()).map_err(errno_io)?;
    let raw = copy.into_raw_fd();
    let dir = unsafe { nix::libc::fdopendir(raw) };
    if dir.is_null() {
        let error = io::Error::last_os_error();
        drop(unsafe { OwnedFd::from_raw_fd(raw) });
        return Err(error);
    }
    let dir = DirStream(dir);
    let mut entries = Vec::new();
    loop {
        nix::errno::Errno::clear();
        let entry = unsafe { nix::libc::readdir(dir.0) };
        if entry.is_null() {
            let errno = nix::errno::Errno::last_raw();
            if errno != 0 {
                return Err(io::Error::from_raw_os_error(errno));
            }
            break;
        }
        let name_ptr = unsafe {
            std::ptr::addr_of!((*entry).d_name).cast::<std::os::raw::c_char>()
        };
        let name = unsafe { CStr::from_ptr(name_ptr) };
        let Ok(name) = name.to_str() else {
            continue;
        };
        if name == "." || name == ".." {
            continue;
        }
        let is_dir = match fstatat(fd, name, AtFlags::empty()) {
            Ok(stat) => is_dir_mode(stat.st_mode),
            Err(_) => false,
        };
        entries.push(DirEntry {
            name: name.to_string(),
            is_dir,
        });
    }
    Ok(entries)
}

pub(crate) fn open_regular_in(parent: BorrowedFd, name: &str) -> io::Result<File> {
    let fd = openat(parent, name, file_flags(), Mode::empty()).map_err(errno_io)?;
    let stat = fstat(fd.as_fd()).map_err(errno_io)?;
    if !is_reg_mode(stat.st_mode) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no ordinary file",
        ));
    }
    Ok(File::from(fd))
}

fn plain(name: &str) -> String {
    let parts: Vec<&str> = name
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if name.starts_with('/') && !parts.is_empty() {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

fn has_git(name: &str) -> bool {
    name.split('/').any(|part| {
        part.chars()
            .flat_map(char::to_lowercase)
            .collect::<String>()
            == ".git"
    })
}

fn fence_length(shown: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for byte in shown.bytes() {
        if byte == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    3.max(1 + longest)
}

fn errno_io(error: nix::errno::Errno) -> io::Error {
    io::Error::from_raw_os_error(error as i32)
}

/// Opens the file `name` in `root` for reading. Goes down folder by folder from an open one, because a worker may
/// change the tree at the same time: what is opened is what was checked, and a link is refused wherever it stands.
pub fn open_inside<R: AsRef<Path>>(root: R, name: &str) -> io::Result<File> {
    open_inside_with(root, name, &mut |_, _| {})
}

/// Same as [`open_inside`], with a hook around every folder step. Meant for tests that swap a part while it is read.
#[doc(hidden)]
pub fn open_inside_with<R, F>(root: R, name: &str, hook: &mut F) -> io::Result<File>
where
    R: AsRef<Path>,
    F: FnMut(&str, bool),
{
    let root = root.as_ref();
    let parts: Vec<&str> = name.split('/').collect();
    if parts
        .iter()
        .any(|part| *part == "" || *part == ".." || *part == ".")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a path inside of the project",
        ));
    }
    let flags = file_flags();
    let mut at: OwnedFd = openat(AT_FDCWD, root, flags | OFlag::O_DIRECTORY, Mode::empty())
        .map_err(errno_io)?;
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        hook(part, false);
        let inner = openat(
            at.as_fd(),
            *part,
            flags
                | if last {
                    OFlag::empty()
                } else {
                    OFlag::O_DIRECTORY
                },
            Mode::empty(),
        )
        .map_err(errno_io)?;
        hook(part, true);
        at = inner;
    }
    let stat = fstat(at.as_fd()).map_err(errno_io)?;
    if !is_reg_mode(stat.st_mode) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no ordinary file",
        ));
    }
    Ok(File::from(at))
}
