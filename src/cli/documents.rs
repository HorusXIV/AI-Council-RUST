//! Python module: `cli/documents.py`.
//!
//! The commands `read`, `find`, `ask` and `documents`. Their text is foreign, so control characters are not shown.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use comfy_table::presets::UTF8_FULL;
use comfy_table::{Cell, Table};

use crate::compat;
use crate::config::Settings;
use crate::db::{Database, DbError};
use crate::direct::{Direct, DirectError, DirectOptions};
use crate::documents::answer::{answer, choose};
use crate::documents::intake::{IntakeError, Taken, take_in};
use crate::documents::library::{Library, LibraryError, Source};
use crate::documents::ocr::Ocr;
use crate::documents::reader::Reader;
use crate::documents::share::{ShareError, hand_out};
use crate::models::DataPolicy;
use crate::orchestrator::providers::Providers;
use crate::security::policy::{Reach, decide};

pub const SAYS: [(Source, &str); 3] = [
    (Source::Native, "text of the document"),
    (Source::Ocr, "read from a picture"),
    (Source::None, "nothing readable"),
];

fn says(source: Source) -> &'static str {
    match source {
        Source::Native => "text of the document",
        Source::Ocr => "read from a picture",
        Source::None => "nothing readable",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentsError {
    #[error(transparent)]
    Library(#[from] LibraryError),
    #[error(transparent)]
    Share(#[from] ShareError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

fn expanduser(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if text == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = text.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    } else if let Some(rest) = text.strip_prefix('~') {
        let (name, tail) = match rest.split_once('/') {
            Some((name, tail)) => (name, Some(tail)),
            None => (rest, None),
        };
        if !name.is_empty() {
            if let Ok(Some(user)) = nix::unistd::User::from_name(name) {
                return match tail {
                    Some(tail) => user.dir.join(tail),
                    None => user.dir,
                };
            }
        }
    }
    path.to_path_buf()
}

pub fn library(settings: &Settings) -> Result<Library, LibraryError> {
    Library::new(settings.root.join("state").join("documents.db"))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub async fn read(
    settings: &Settings,
    db: &Rc<Database>,
    console: &mut dyn Write,
    files: &[PathBuf],
) -> Result<i32, DocumentsError> {
    let (direct, provider, why_not) = planet_express(settings, db, "ocr")?;
    let ocr = match (&direct, &provider) {
        (Some(direct), Some(provider)) => provider
            .ocr
            .as_deref()
            .filter(|model| !model.is_empty())
            .map(|model| Ocr::new(Rc::clone(direct), model)),
        _ => None,
    };
    let reader = Reader::new(Rc::new(settings.clone()));
    let shelf = library(settings)?;
    let outcome: Result<bool, DocumentsError> = async {
        let mut failed = false;
        for file in files {
            let taken = match take_in(
                file,
                &reader,
                ocr.as_ref(),
                &shelf,
                Some(settings.concurrency.requests as usize),
            )
            .await
            {
                Ok(taken) => taken,
                Err(IntakeError::Unreadable(error)) => {
                    writeln!(
                        console,
                        "{}: {}",
                        file_name(file),
                        clean(&error.to_string())
                    )?;
                    failed = true;
                    continue;
                }
                Err(IntakeError::Io(error)) => {
                    writeln!(
                        console,
                        "{}: {}",
                        file_name(file),
                        clean(&error.to_string())
                    )?;
                    failed = true;
                    continue;
                }
                Err(IntakeError::Library(error)) => {
                    return Err(DocumentsError::Library(error));
                }
            };
            writeln!(console, "{}", _result(&taken, &why_not))?;
            failed |= ocr.is_some() && !taken.missing.is_empty();
        }
        Ok(failed)
    }
    .await;
    let closed = shelf.close();
    if closed.is_ok() {
        if let Some(direct) = &direct {
            direct.aclose().await;
        }
    }
    closed?;
    Ok(if outcome? { 1 } else { 0 })
}

pub fn planet_express(
    settings: &Settings,
    db: &Rc<Database>,
    need: &str,
) -> Result<
    (
        Option<Rc<Direct>>,
        Option<crate::config::ProviderConfig>,
        String,
    ),
    DocumentsError,
> {
    let has_model = |provider: &crate::config::ProviderConfig| {
        if need == "ocr" {
            provider
                .ocr
                .as_deref()
                .is_some_and(|model| !model.is_empty())
        } else {
            !provider.models.is_empty()
        }
    };
    let found = settings.providers.iter().find(|(_, provider)| {
        provider.enabled
            && provider.reach != Reach::External
            && provider
                .base_url
                .as_deref()
                .is_some_and(|url| !url.is_empty())
            && provider
                .api_key_file
                .as_deref()
                .is_some_and(|path| !path.is_empty())
            && has_model(provider)
    });
    let Some((name, provider)) = found else {
        let what = if need == "ocr" {
            "an OCR model"
        } else {
            "a model"
        };
        return Ok((
            None,
            None,
            format!("no provider with {what} is switched on"),
        ));
    };
    let name = name.clone();
    let provider = provider.clone();
    let verdict = decide(provider.reach, DataPolicy::LocalOnly, settings.fhnw_allowed);
    if !verdict.allowed {
        return Ok((None, None, verdict.reason));
    }
    if !Providers::new(Rc::clone(db)).status(&name)?.available() {
        return Ok((
            None,
            None,
            format!("{name} is paused or cannot be reached at the moment"),
        ));
    }
    let base_url = provider
        .base_url
        .as_deref()
        .expect("ProviderConfig has a base_url");
    let key_file = provider
        .api_key_file
        .as_deref()
        .expect("ProviderConfig has an api_key_file");
    let key = fs::read_to_string(expanduser(Path::new(key_file)))?
        .trim()
        .to_string();
    let direct = Direct::new(
        base_url,
        &key,
        DirectOptions {
            at_once: settings.concurrency.requests as usize,
            ..DirectOptions::default()
        },
    );
    Ok((Some(Rc::new(direct)), Some(provider), String::new()))
}

pub fn _result(taken: &Taken, why_not: &str) -> String {
    let mut said = format!(
        "{}: {} pages, id {}",
        clean(&taken.document.name),
        taken.document.pages,
        taken.document.id
    );
    if taken.read != 0 {
        said.push_str(&format!(", {} of them read by the OCR model", taken.read));
    }
    if !taken.missing.is_empty() {
        let numbers = taken
            .missing
            .keys()
            .map(|number| number.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        said.push_str(&format!(
            "\n  not read, because there are pictures on them: {numbers}"
        ));
        let reason = if why_not.is_empty() {
            taken
                .missing
                .values()
                .next()
                .map(|why| clean(why))
                .unwrap_or_default()
        } else {
            why_not.to_string()
        };
        said.push_str(&format!("\n  {reason}"));
    }
    said
}

pub fn find(
    settings: &Settings,
    console: &mut dyn Write,
    words: &str,
    limit: i64,
) -> Result<i32, DocumentsError> {
    let shelf = library(settings)?;
    let found = shelf.search(words, Some(limit), false);
    let closed = shelf.close();
    if let Err(error) = closed {
        return Err(error.into());
    }
    let hits = found?;
    for hit in &hits {
        let source = if hit.source == Source::Native {
            String::new()
        } else {
            format!(" ({})", says(hit.source))
        };
        writeln!(
            console,
            "{}, page {}{}  {}",
            clean(&hit.name),
            hit.page,
            source,
            hit.document
        )?;
        writeln!(console, "  {}", clean(&hit.snippet))?;
    }
    if hits.is_empty() {
        writeln!(console, "Nothing found.")?;
        return Ok(1);
    }
    Ok(0)
}

pub async fn ask<S: AsRef<str>>(
    settings: &Settings,
    db: &Rc<Database>,
    console: &mut dyn Write,
    question: &str,
    documents: &[S],
) -> Result<i32, DocumentsError> {
    let shelf = library(settings)?;
    let chosen = choose(&shelf, question, documents);
    let closed = shelf.close();
    if let Err(error) = closed {
        return Err(error.into());
    }
    let passages = chosen?;
    if passages.is_empty() {
        writeln!(console, "Nothing in the library fits this question.")?;
        return Ok(1);
    }
    let (direct, provider, why_not) = planet_express(settings, db, "models")?;
    let (Some(direct), Some(provider)) = (direct, provider) else {
        writeln!(console, "Not asked: {why_not}")?;
        return Ok(1);
    };
    let model = &provider.models[0];
    let outcome: Result<crate::documents::answer::Answer, DirectError> =
        answer(direct.as_ref(), model, question, &passages).await;
    direct.aclose().await;
    let found = match outcome {
        Ok(found) => found,
        Err(error) => {
            writeln!(console, "No answer: {}", clean(&error.to_string()))?;
            return Ok(1);
        }
    };
    writeln!(console, "{}", clean(&found.text))?;
    for passage in &found.passages {
        let source = if passage.source == Source::Native {
            String::new()
        } else {
            format!(" ({})", says(passage.source))
        };
        writeln!(
            console,
            "  {}, page {}{}  {}",
            clean(&passage.name),
            passage.page,
            source,
            passage.document
        )?;
    }
    if found.passages.is_empty() {
        writeln!(console, "  The model named no page for this.")?;
    }
    Ok(0)
}

pub fn known(settings: &Settings) -> Result<HashSet<String>, DocumentsError> {
    let shelf = library(settings)?;
    let documents = shelf.documents();
    let closed = shelf.close();
    if let Err(error) = closed {
        return Err(error.into());
    }
    Ok(documents?.into_iter().map(|document| document.id).collect())
}

pub fn share_with<S: AsRef<str>>(
    settings: &Settings,
    job_id: &str,
    ids: &[S],
) -> Result<(), DocumentsError> {
    let shelf = library(settings)?;
    let handed = hand_out(&shelf, ids, &settings.documents(job_id));
    let closed = shelf.close();
    if let Err(error) = closed {
        return Err(error.into());
    }
    handed?;
    Ok(())
}

pub fn show(
    settings: &Settings,
    console: &mut dyn Write,
    id: Option<&str>,
    page: Option<i64>,
    remove: bool,
) -> Result<i32, DocumentsError> {
    let shelf = library(settings)?;
    let Some(id) = id else {
        let documents = shelf.documents();
        let closed = shelf.close();
        if let Err(error) = closed {
            return Err(error.into());
        }
        let documents = documents?;
        let mut table = Table::new();
        table.load_preset(UTF8_FULL);
        table.set_header(vec!["id", "document", "pages"]);
        for document in &documents {
            table.add_row(vec![
                Cell::new(&document.id),
                Cell::new(clean(&document.name)),
                Cell::new(document.pages.to_string()),
            ]);
        }
        writeln!(console, "{table}")?;
        return Ok(0);
    };
    let entries = match shelf.entries(id) {
        Ok(entries) => entries,
        Err(error) => {
            let closed = shelf.close();
            if let Err(close_error) = closed {
                return Err(close_error.into());
            }
            return Err(error.into());
        }
    };
    if remove {
        let removed = shelf.remove(id);
        let closed = shelf.close();
        if let Err(error) = closed {
            return Err(error.into());
        }
        removed?;
        writeln!(
            console,
            "Removed from the library. The file itself is unchanged."
        )?;
        return Ok(0);
    }
    let closed = shelf.close();
    if let Err(error) = closed {
        return Err(error.into());
    }
    for entry in entries {
        if page.is_none() || page == Some(entry.number) {
            writeln!(console, "--- page {}, {}", entry.number, says(entry.source))?;
            writeln!(console, "{}", clean(&entry.text))?;
        }
    }
    Ok(0)
}

pub fn clean(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if compat::is_printable(ch) || ch == '\n' {
                ch
            } else {
                ' '
            }
        })
        .collect()
}
