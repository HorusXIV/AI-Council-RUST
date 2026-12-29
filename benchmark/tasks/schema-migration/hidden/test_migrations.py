import sqlite3

import pytest

from notes import SCHEMA_VERSION, Note, add_note, get_note, list_notes, migrate

V1_SCHEMA = """
CREATE TABLE notes (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    tags TEXT NOT NULL DEFAULT ''
)
"""


def version(connection):
    return connection.execute("PRAGMA user_version").fetchone()[0]


def columns(connection, table):
    return [row[1] for row in connection.execute(f"PRAGMA table_info({table})")]


def make_v1(rows=()):
    connection = sqlite3.connect(":memory:")
    connection.execute(V1_SCHEMA)
    for title, body, tags in rows:
        connection.execute(
            "INSERT INTO notes (title, body, tags) VALUES (?, ?, ?)",
            (title, body, tags),
        )
    connection.execute("PRAGMA user_version = 1")
    connection.commit()
    return connection


def tags_for(connection, note_id):
    rows = connection.execute(
        "SELECT tag FROM note_tags WHERE note_id = ? ORDER BY tag",
        (note_id,),
    )
    return [row[0] for row in rows]


def test_schema_version_is_two():
    assert SCHEMA_VERSION == 2


def test_migrate_splits_tags_and_keeps_notes():
    connection = make_v1(
        [
            ("First", "Body one", " work , home, , work "),
            ("Second", "Body two", ""),
            ("Third", "Body three", "solo"),
        ]
    )
    assert migrate(connection) == 2
    assert version(connection) == 2
    assert columns(connection, "notes") == ["id", "title", "body"]
    assert connection.execute("SELECT id, title, body FROM notes ORDER BY id").fetchall() == [
        (1, "First", "Body one"),
        (2, "Second", "Body two"),
        (3, "Third", "Body three"),
    ]
    assert tags_for(connection, 1) == ["home", "work"]
    assert tags_for(connection, 2) == []
    assert tags_for(connection, 3) == ["solo"]
    count = connection.execute("SELECT COUNT(*) FROM note_tags WHERE note_id = 1").fetchone()[0]
    assert count == 2


def test_migrate_is_idempotent():
    connection = make_v1([("Only", "Body", "b, a, b")])
    assert migrate(connection) == 2
    assert migrate(connection) == 2
    assert version(connection) == 2
    assert columns(connection, "notes") == ["id", "title", "body"]
    assert tags_for(connection, 1) == ["a", "b"]
    assert connection.execute("SELECT COUNT(*) FROM note_tags").fetchone()[0] == 2


def test_failure_leaves_version_one_untouched():
    connection = make_v1([("Keep", "Body", "alpha, beta, alpha")])

    def denied(action, arg1, arg2, database, trigger):
        if action == sqlite3.SQLITE_INSERT and arg1 == "note_tags":
            return sqlite3.SQLITE_DENY
        return sqlite3.SQLITE_OK

    connection.set_authorizer(denied)
    with pytest.raises(sqlite3.DatabaseError):
        migrate(connection)
    connection.set_authorizer(None)
    assert version(connection) == 1
    assert columns(connection, "notes") == ["id", "title", "body", "tags"]
    assert connection.execute("SELECT title, body, tags FROM notes").fetchall() == [
        ("Keep", "Body", "alpha, beta, alpha"),
    ]
    exists = connection.execute(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'note_tags'"
    ).fetchone()
    assert exists is None
    assert migrate(connection) == 2
    assert tags_for(connection, 1) == ["alpha", "beta"]


def test_fresh_database_ends_at_version_two():
    connection = sqlite3.connect(":memory:")
    assert migrate(connection) == 2
    assert version(connection) == 2
    assert columns(connection, "notes") == ["id", "title", "body"]
    assert columns(connection, "note_tags") == ["note_id", "tag"]


def test_add_note_uses_note_tags_table():
    connection = make_v1()
    assert migrate(connection) == 2
    first = add_note(connection, "New", "Body", (" work ", "", "work", "home"))
    second = add_note(connection, "Plain")
    assert get_note(connection, first) == Note(first, "New", "Body", ("work", "home"))
    assert get_note(connection, second) == Note(second, "Plain", "", ())
    assert tags_for(connection, first) == ["home", "work"]
    assert tags_for(connection, second) == []


def test_migrated_notes_are_readable():
    connection = make_v1([("Old", "Body", "b, a, b")])
    assert migrate(connection) == 2
    assert get_note(connection, 1) == Note(1, "Old", "Body", ("b", "a"))
    assert get_note(connection, 2) is None


def test_list_notes_after_migration():
    connection = make_v1([("Old", "Body", "x")])
    assert migrate(connection) == 2
    new = add_note(connection, "New", "Other", ("y",))
    assert list_notes(connection) == [
        Note(1, "Old", "Body", ("x",)),
        Note(new, "New", "Other", ("y",)),
    ]


def test_newer_database_version_is_rejected():
    connection = sqlite3.connect(":memory:")
    connection.execute("PRAGMA user_version = 3")
    with pytest.raises(ValueError):
        migrate(connection)
    assert version(connection) == 3
