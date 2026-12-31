//! Python module: `documents/library.py`.
//!
//! The text of documents in SQLite, page by page, with full-text search. It can be made again from the documents.

use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

use crate::compat;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS documents (id TEXT PRIMARY KEY, name TEXT NOT NULL, pages INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS entries (
  document TEXT NOT NULL, number INTEGER NOT NULL, source TEXT NOT NULL, text TEXT NOT NULL,
  PRIMARY KEY (document, number)
) STRICT;
CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
  document UNINDEXED, number UNINDEXED, text, tokenize = 'unicode61 remove_diacritics 2'
);
"#;

/// `Source` is a StrEnum in the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// The text that the document contains.
    Native,
    /// Read from a picture of the page, can contain mistakes.
    Ocr,
    None,
}

impl Source {
    pub const ALL: &'static [Self] = &[Self::Native, Self::Ocr, Self::None];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Ocr => "ocr",
            Self::None => "none",
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Source {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "native" => Ok(Self::Native),
            "ocr" => Ok(Self::Ocr),
            "none" => Ok(Self::None),
            _ => Err(format!("{} is not a valid Source", compat::repr_str(value))),
        }
    }
}

impl Serialize for Source {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(de::Error::custom)
    }
}

fn deserialize_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = i64::deserialize(deserializer)?;
    if value < 1 {
        return Err(de::Error::custom(
            "Input should be greater than or equal to 1",
        ));
    }
    Ok(value)
}

/// One page. The page number is that of the document, so that everything can be looked up there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    #[serde(deserialize_with = "deserialize_number")]
    pub number: i64,
    pub source: Source,
    #[serde(default)]
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub id: String,
    pub name: String,
    pub pages: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hit {
    /// Its id.
    pub document: String,
    pub name: String,
    pub page: i64,
    pub source: Source,
    pub snippet: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
}

struct Transaction<'a> {
    conn: &'a Connection,
    finished: bool,
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.conn.execute("ROLLBACK", []);
        }
    }
}

pub struct Library {
    conn: Connection,
}

impl Library {
    /// Creates the tables if they are missing. Text is found without regard to case and accents
    /// (FTS5 with the tokenizer "unicode61 remove_diacritics 2").
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Library, LibraryError> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        for statement in SCHEMA
            .split(';')
            .filter(|statement| !statement.trim().is_empty())
        {
            conn.execute(statement, [])?;
        }
        Ok(Library { conn })
    }

    /// Alias of `new`, as `Database::open`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Library, LibraryError> {
        Self::new(path)
    }

    fn begin(&self) -> Result<Transaction<'_>, LibraryError> {
        self.conn.execute("BEGIN IMMEDIATE", [])?;
        Ok(Transaction {
            conn: &self.conn,
            finished: false,
        })
    }

    fn commit(&self, mut tx: Transaction<'_>) -> Result<(), LibraryError> {
        self.conn.execute("COMMIT", [])?;
        tx.finished = true;
        Ok(())
    }

    /// Put a document in, in one transaction. One with the same id is replaced.
    pub fn add(&self, id: &str, name: &str, entries: &[Entry]) -> Result<(), LibraryError> {
        let tx = self.begin()?;
        self.delete(id)?;
        self.conn.execute(
            "INSERT INTO documents (id, name, pages) VALUES (?, ?, ?)",
            rusqlite::params![id, name, entries.len() as i64],
        )?;
        for entry in entries {
            self.conn.execute(
                "INSERT INTO entries (document, number, source, text) VALUES (?, ?, ?, ?)",
                rusqlite::params![id, entry.number, entry.source.as_str(), entry.text],
            )?;
            self.conn.execute(
                "INSERT INTO entries_fts (document, number, text) VALUES (?, ?, ?)",
                rusqlite::params![id, entry.number, entry.text],
            )?;
        }
        self.commit(tx)
    }

    /// Nothing of it can be found afterwards. An unknown id is no error.
    pub fn remove(&self, id: &str) -> Result<(), LibraryError> {
        let tx = self.begin()?;
        self.delete(id)?;
        self.commit(tx)
    }

    /// Removes all rows of a document, inside a transaction.
    fn delete(&self, id: &str) -> Result<(), LibraryError> {
        self.conn
            .execute("DELETE FROM entries_fts WHERE document = ?", [id])?;
        self.conn
            .execute("DELETE FROM entries WHERE document = ?", [id])?;
        self.conn
            .execute("DELETE FROM documents WHERE id = ?", [id])?;
        Ok(())
    }

    /// Sorted by name, then id.
    pub fn documents(&self) -> Result<Vec<Document>, LibraryError> {
        let mut statement = self
            .conn
            .prepare("SELECT id, name, pages FROM documents ORDER BY name, id")?;
        let mut rows = statement.query([])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.push(Document {
                id: row.get(0)?,
                name: row.get(1)?,
                pages: row.get(2)?,
            });
        }
        Ok(found)
    }

    /// The pages in order. `NotFound` if there is no such document.
    pub fn entries(&self, id: &str) -> Result<Vec<Entry>, LibraryError> {
        let exists: Option<i64> = self
            .conn
            .query_row("SELECT 1 FROM documents WHERE id = ?", [id], |row| {
                row.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(LibraryError::NotFound(format!("no such document: {id}")));
        }
        let mut statement = self.conn.prepare(
            "SELECT number, source, text FROM entries WHERE document = ? ORDER BY number",
        )?;
        let mut rows = statement.query([id])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let source_text: String = row.get(1)?;
            let source = Source::from_str(&source_text).map_err(LibraryError::Invalid)?;
            found.push(Entry {
                number: row.get(0)?,
                source,
                text: row.get(2)?,
            });
        }
        Ok(found)
    }

    /// Pages with all of the words, best first. The last word may be the beginning of a longer one.
    /// With `any_word`, one of the words is enough, and all of them are whole words. Whatever a person
    /// types is only text: quotes, minus, star, colon or AND have no meaning. Without a letter or digit
    /// in `words` nothing is found. `snippet` has at most about 20 words around the hit, in one line,
    /// with the words that were found in `** **`.
    pub fn search(
        &self,
        words: &str,
        limit: Option<i64>,
        any_word: bool,
    ) -> Result<Vec<Hit>, LibraryError> {
        let query = r#match(words, any_word);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self.conn.prepare(
            r#"
            SELECT d.id, d.name, e.number, e.source, snippet(entries_fts, 2, '**', '**', ' … ', 20) AS snippet
            FROM entries_fts
            JOIN entries e ON e.document = entries_fts.document AND e.number = entries_fts.number
            JOIN documents d ON d.id = e.document
            WHERE entries_fts MATCH ?
            ORDER BY bm25(entries_fts)
            LIMIT ?
            "#,
        )?;
        let mut rows = statement.query(rusqlite::params![query, limit.unwrap_or(20)])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            let source_text: String = row.get(3)?;
            let source = Source::from_str(&source_text).map_err(LibraryError::Invalid)?;
            let snippet: String = row.get(4)?;
            hits.push(Hit {
                document: row.get(0)?,
                name: row.get(1)?,
                page: row.get(2)?,
                source,
                snippet: snippet.split_whitespace().collect::<Vec<_>>().join(" "),
            });
        }
        Ok(hits)
    }

    pub fn close(self) -> Result<(), LibraryError> {
        self.conn
            .close()
            .map_err(|(_, error)| LibraryError::Sqlite(error))
    }
}

/// An FTS5 query of quoted terms, with only the last one as a prefix.
fn r#match(words: &str, any_word: bool) -> String {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in words.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.is_empty() {
        return String::new();
    }
    let mut quoted: Vec<String> = tokens
        .into_iter()
        .map(|token| format!("\"{token}\""))
        .collect();
    if any_word {
        quoted.join(" OR ")
    } else {
        if let Some(last) = quoted.last_mut() {
            last.push('*');
        }
        quoted.join(" ")
    }
}
