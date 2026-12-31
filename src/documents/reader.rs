//! Python module: `documents/reader.py`.
//!
//! Opens PDF files. They can come from anywhere, so the programs that read them run in the sandbox without network.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

use async_trait::async_trait;
use regex::Regex;
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::config::{OrderedMap, Settings};
use crate::documents::pages::{Page, pages};
use crate::security::protected::redact;
use crate::security::sandbox::{self, Sandbox};

pub const TIMEOUT: f64 = 120.0;
pub const MAX_PAGES: i64 = 2000;
pub const MAX_TEXT: usize = 50_000_000;
/// Pixels of a picture, for A4 about 190 dpi.
pub const LONG_SIDE: i64 = 2200;
/// Where the PDF is in the sandbox.
pub const PDF: &str = "/in/document.pdf";
pub const TAKE_APART: &str = "pdfinfo /in/document.pdf > info && pdftotext -layout -enc UTF-8 /in/document.pdf text && pdfimages -list /in/document.pdf > images";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Unreadable(pub String);

/// The errors of reading a PDF: a document that cannot be read, or the file system.
#[derive(Debug, thiserror::Error)]
pub enum ReaderError {
    #[error(transparent)]
    Unreadable(#[from] Unreadable),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[async_trait(?Send)]
pub trait PageSource {
    async fn pages(&self, pdf: &Path) -> Result<Vec<Page>, ReaderError>;
    async fn picture(&self, pdf: &Path, number: i64) -> Result<Vec<u8>, ReaderError>;
}

pub struct Reader {
    pub settings: Rc<Settings>,
    pub max_pages: i64,
    pub max_text: usize,
    pub take_apart: String,
    pub cancel: CancellationToken,
    room: Semaphore,
}

static PAGES_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^Pages:\s+(\d+)$").expect("the expression for the pages of a PDF")
});

fn unreadable(message: impl Into<String>) -> ReaderError {
    ReaderError::Unreadable(Unreadable(message.into()))
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl Reader {
    pub fn new(settings: Rc<Settings>) -> Self {
        let room = Semaphore::new(settings.concurrency.builds as usize);
        Reader {
            settings,
            max_pages: MAX_PAGES,
            max_text: MAX_TEXT,
            take_apart: TAKE_APART.to_string(),
            cancel: CancellationToken::new(),
            room,
        }
    }

    pub async fn pages(&self, pdf: &Path) -> Result<Vec<Page>, ReaderError> {
        let command = self.take_apart.clone();
        let folder = self.run(pdf, &command).await?;
        let info = take(&folder.path().join("info"), self.max_text)?;
        let info = String::from_utf8_lossy(&info);
        let found = PAGES_LINE.captures(&info);
        let Some(found) = found else {
            return Err(unreadable(format!(
                "{}: nobody knows how many pages it has",
                name_of(pdf)
            )));
        };
        let raw = found.get(1).map(|part| part.as_str()).unwrap_or("");
        let count: i64 = match raw.parse() {
            Ok(count) => count,
            Err(_) => {
                return Err(unreadable(format!(
                    "{} has {raw} pages, more than {}",
                    name_of(pdf),
                    self.max_pages
                )));
            }
        };
        if count > self.max_pages {
            return Err(unreadable(format!(
                "{} has {count} pages, more than {}",
                name_of(pdf),
                self.max_pages
            )));
        }
        let text = take(&folder.path().join("text"), self.max_text)?;
        let images = take(&folder.path().join("images"), self.max_text)?;
        let text = String::from_utf8_lossy(&text);
        let images = String::from_utf8_lossy(&images);
        Ok(pages(count, &text, &images))
    }

    /// One page as PNG.
    pub async fn picture(&self, pdf: &Path, number: i64) -> Result<Vec<u8>, ReaderError> {
        let command = format!(
            "pdftoppm -f {number} -l {number} -scale-to {LONG_SIDE} -singlefile -png {PDF} page"
        );
        let folder = self.run(pdf, &command).await?;
        take(&folder.path().join("page.png"), self.max_text)
    }

    /// The folder in which the command has left its files.
    async fn run(&self, pdf: &Path, command: &str) -> Result<TempDir, ReaderError> {
        let run_dir = self.settings.run_dir();
        fs::create_dir_all(&run_dir)?;
        let made = tempfile::Builder::new().tempdir_in(&run_dir)?;
        let resolved = fs::canonicalize(pdf)?;
        let mut readonly: OrderedMap<PathBuf> = OrderedMap::new();
        readonly.insert(PDF.to_string(), resolved);
        let box_ = Sandbox {
            workspace: made.path().to_path_buf(),
            writable: true,
            readonly,
            limits: self.settings.sandbox.clone(),
            ..Default::default()
        };
        let args = vec!["sh".to_string(), "-c".to_string(), command.to_string()];
        let done = {
            let _permit = self
                .room
                .acquire()
                .await
                .expect("the room semaphore is never closed");
            sandbox::run(
                &box_,
                &args,
                TIMEOUT,
                &self.settings.slice,
                None,
                self.cancel.clone(),
            )
            .await
        };
        let done = match done {
            Ok(done) => done,
            Err(error) => {
                return Err(unreadable(format!(
                    "{} was not opened: {error}",
                    name_of(pdf)
                )));
            }
        };
        if done.exit_code != 0 {
            let why = if done.timed_out {
                "it took too long".to_string()
            } else {
                let visible = redact(done.output.trim());
                tail_chars(&visible, 300).to_string()
            };
            let why = if why.is_empty() {
                format!("exit code {}", done.exit_code)
            } else {
                why
            };
            return Err(unreadable(format!(
                "{} cannot be read: {why}",
                name_of(pdf)
            )));
        }
        Ok(made)
    }
}

#[async_trait(?Send)]
impl PageSource for Reader {
    async fn pages(&self, pdf: &Path) -> Result<Vec<Page>, ReaderError> {
        Reader::pages(self, pdf).await
    }

    async fn picture(&self, pdf: &Path, number: i64) -> Result<Vec<u8>, ReaderError> {
        Reader::picture(self, pdf, number).await
    }
}

/// What a program in the sandbox has left there can be anything, also a link to somewhere else.
fn take(file: &Path, max_text: usize) -> Result<Vec<u8>, ReaderError> {
    let name = name_of(file);
    let about =
        fs::symlink_metadata(file).map_err(|_| unreadable(format!("there is no {name}")))?;
    if !about.file_type().is_file() || about.len() > max_text as u64 {
        return Err(unreadable(format!("{name} is no file or too large")));
    }
    Ok(fs::read(file)?)
}

fn tail_chars(text: &str, count: usize) -> &str {
    let total = text.chars().count();
    if total <= count {
        return text;
    }
    let skip = total - count;
    let index = text
        .char_indices()
        .nth(skip)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    &text[index..]
}
