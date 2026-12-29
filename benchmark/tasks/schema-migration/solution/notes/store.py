"""Read and write notes."""

import sqlite3
from collections.abc import Iterable
from dataclasses import dataclass


@dataclass(frozen=True)
class Note:
    id: int
    title: str
    body: str
    tags: tuple[str, ...]


def _clean_tags(parts: Iterable[str]) -> tuple[str, ...]:
    result = []
    seen = set()
    for part in parts:
        tag = part.strip()
        if tag and tag not in seen:
            seen.add(tag)
            result.append(tag)
    return tuple(result)


def add_note(connection: sqlite3.Connection, title: str, body: str = "", tags: Iterable[str] = ()) -> int:
    cleaned = _clean_tags(tags)
    cursor = connection.execute(
        "INSERT INTO notes (title, body) VALUES (?, ?)",
        (title, body),
    )
    note_id = cursor.lastrowid
    connection.executemany(
        "INSERT INTO note_tags (note_id, tag) VALUES (?, ?)",
        [(note_id, tag) for tag in cleaned],
    )
    connection.commit()
    return note_id


def get_note(connection: sqlite3.Connection, note_id: int) -> Note | None:
    row = connection.execute("SELECT id, title, body FROM notes WHERE id = ?", (note_id,)).fetchone()
    if row is None:
        return None
    tags = tuple(
        tag
        for (tag,) in connection.execute(
            "SELECT tag FROM note_tags WHERE note_id = ? ORDER BY rowid",
            (note_id,),
        )
    )
    return Note(id=row[0], title=row[1], body=row[2], tags=tags)


def list_notes(connection: sqlite3.Connection) -> list[Note]:
    ids = connection.execute("SELECT id FROM notes ORDER BY id").fetchall()
    return [note for (note_id,) in ids if (note := get_note(connection, note_id)) is not None]
