"""Read and write notes."""

import sqlite3
from dataclasses import dataclass


@dataclass(frozen=True)
class Note:
    id: int
    title: str
    body: str
    tags: tuple[str, ...]


def _split_tags(text: str) -> tuple[str, ...]:
    result = []
    seen = set()
    for part in text.split(","):
        tag = part.strip()
        if tag and tag not in seen:
            seen.add(tag)
            result.append(tag)
    return tuple(result)


def add_note(connection: sqlite3.Connection, title: str, body: str = "", tags: tuple[str, ...] = ()) -> int:
    cursor = connection.execute(
        "INSERT INTO notes (title, body, tags) VALUES (?, ?, ?)",
        (title, body, ",".join(tags)),
    )
    connection.commit()
    return cursor.lastrowid


def get_note(connection: sqlite3.Connection, note_id: int) -> Note | None:
    row = connection.execute("SELECT id, title, body, tags FROM notes WHERE id = ?", (note_id,)).fetchone()
    if row is None:
        return None
    return Note(id=row[0], title=row[1], body=row[2], tags=_split_tags(row[3]))


def list_notes(connection: sqlite3.Connection) -> list[Note]:
    ids = connection.execute("SELECT id FROM notes ORDER BY id").fetchall()
    return [note for (note_id,) in ids if (note := get_note(connection, note_id)) is not None]
