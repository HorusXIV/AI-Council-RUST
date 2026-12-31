//! Python module: `documents/intake.py`.
//!
//! The way of a document into the library: its own text where it has some, the OCR model for the rest.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::direct::DirectError;
use crate::documents::library::{Document, Entry, Library, LibraryError, Source};
use crate::documents::ocr::PictureReader;
use crate::documents::pages::{Kind, Page};
use crate::documents::reader::{PageSource, ReaderError, Unreadable};

/// Pages that are pictures in memory at the same time, without a word from the caller.
pub const AT_ONCE: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Taken {
    pub document: Document,
    /// Pages that the OCR model has read.
    #[serde(default)]
    pub read: i64,
    /// Pages with a picture that nobody has read, and why.
    #[serde(default)]
    pub missing: BTreeMap<i64, String>,
}

#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    #[error(transparent)]
    Unreadable(#[from] Unreadable),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Library(#[from] LibraryError),
}

impl From<ReaderError> for IntakeError {
    fn from(error: ReaderError) -> Self {
        match error {
            ReaderError::Unreadable(error) => IntakeError::Unreadable(error),
            ReaderError::Io(error) => IntakeError::Io(error),
        }
    }
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn without_ocr(page: &Page) -> Entry {
    Entry {
        number: page.number,
        source: if page.text.is_empty() {
            Source::None
        } else {
            Source::Native
        },
        text: page.text.clone(),
    }
}

async fn entry<R, O>(
    page: &Page,
    pdf: &Path,
    reader: &R,
    ocr: Option<&O>,
    room: &Semaphore,
) -> Result<(Entry, Option<(i64, String)>), IntakeError>
where
    R: PageSource + ?Sized,
    O: PictureReader + ?Sized,
{
    if matches!(page.kind, Kind::Text | Kind::Empty) {
        return Ok((without_ocr(page), None));
    }
    let Some(ocr) = ocr else {
        let error = DirectError("it is a picture, and no OCR model may see it".to_string());
        return Ok((without_ocr(page), Some((page.number, error.to_string()))));
    };
    let _permit = room
        .acquire()
        .await
        .expect("the room semaphore is never closed");
    let png = match reader.picture(pdf, page.number).await {
        Ok(png) => png,
        Err(ReaderError::Unreadable(error)) => {
            return Ok((without_ocr(page), Some((page.number, error.to_string()))));
        }
        Err(other) => return Err(other.into()),
    };
    match ocr.read(&png).await {
        Ok(seen) => {
            let mut parts = Vec::new();
            if !page.text.is_empty() {
                parts.push(page.text.as_str());
            }
            if !seen.is_empty() {
                parts.push(seen.as_str());
            }
            Ok((
                Entry {
                    number: page.number,
                    source: Source::Ocr,
                    text: parts.join("\n\n"),
                },
                None,
            ))
        }
        Err(error) => Ok((without_ocr(page), Some((page.number, error.to_string())))),
    }
}

/// Put a PDF into the library. Without `ocr` nothing leaves this computer, and pictures stay unread. The id comes
/// from the content, so the same file is never there twice, and taking it in again replaces it. Only `at_once` pages
/// are pictures in memory at the same time.
pub async fn take_in<R, O>(
    pdf: &Path,
    reader: &R,
    ocr: Option<&O>,
    library: &Library,
    at_once: Option<usize>,
) -> Result<Taken, IntakeError>
where
    R: PageSource + ?Sized,
    O: PictureReader + ?Sized,
{
    let found = reader.pages(pdf).await?;
    let room = Semaphore::new(at_once.unwrap_or(AT_ONCE));
    let futures = found
        .iter()
        .map(|page| entry(page, pdf, reader, ocr, &room));
    let results = join_all(futures).await;
    let mut entries = Vec::with_capacity(found.len());
    let mut missing = BTreeMap::new();
    for result in results {
        let (entry, miss) = result?;
        if let Some((number, why)) = miss {
            missing.insert(number, why);
        }
        entries.push(entry);
    }
    let path = pdf.to_path_buf();
    let document_id = tokio::task::spawn_blocking(move || id(&path))
        .await
        .map_err(|error| IntakeError::Io(io::Error::other(error)))??;
    let name = name_of(pdf);
    library.add(&document_id, &name, &entries)?;
    let read = entries
        .iter()
        .filter(|entry| entry.source == Source::Ocr)
        .count() as i64;
    let document = Document {
        id: document_id,
        name,
        pages: entries.len() as i64,
    };
    Ok(Taken {
        document,
        read,
        missing,
    })
}

/// The first 16 hex digits of the SHA-256 of the file.
pub fn id(file: &Path) -> io::Result<String> {
    let mut file = File::open(file)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let hex = format!("{digest:x}");
    Ok(hex[..16].to_string())
}
