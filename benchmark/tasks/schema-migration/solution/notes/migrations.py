"""Schema migrations for the notes database."""

import sqlite3
from collections.abc import Callable

SCHEMA_VERSION = 2

_V1 = """
CREATE TABLE notes (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    tags TEXT NOT NULL DEFAULT ''
)
"""

_NOTE_TAGS = """
CREATE TABLE note_tags (
    note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    tag TEXT NOT NULL,
    PRIMARY KEY (note_id, tag)
)
"""


def _version(connection: sqlite3.Connection) -> int:
    return connection.execute("PRAGMA user_version").fetchone()[0]


def migrate(connection: sqlite3.Connection) -> int:
    """Bring the database to the current schema version and return the version."""
    version = _version(connection)
    if version > SCHEMA_VERSION:
        raise ValueError(f"database version {version} is newer than version {SCHEMA_VERSION}")
    if version == 0:
        connection.execute(_V1)
        connection.execute("PRAGMA user_version = 1")
        connection.commit()
        version = 1
    if version == 1:
        _in_transaction(connection, _migrate_1_to_2, 2)
        version = 2
    return version


def _in_transaction(connection: sqlite3.Connection, step: Callable[[sqlite3.Connection], None], version: int) -> None:
    try:
        connection.execute("BEGIN")
        step(connection)
        connection.execute(f"PRAGMA user_version = {version}")
        connection.execute("COMMIT")
    except BaseException:
        if connection.in_transaction:
            connection.execute("ROLLBACK")
        raise


def _migrate_1_to_2(connection: sqlite3.Connection) -> None:
    connection.execute(_NOTE_TAGS)
    rows = connection.execute("SELECT id, tags FROM notes ORDER BY id").fetchall()
    for note_id, text in rows:
        for tag in _split_tags(text):
            connection.execute(
                "INSERT INTO note_tags (note_id, tag) VALUES (?, ?)",
                (note_id, tag),
            )
    connection.execute("ALTER TABLE notes DROP COLUMN tags")


def _split_tags(text: str) -> tuple[str, ...]:
    result = []
    seen = set()
    for part in text.split(","):
        tag = part.strip()
        if tag and tag not in seen:
            seen.add(tag)
            result.append(tag)
    return tuple(result)
