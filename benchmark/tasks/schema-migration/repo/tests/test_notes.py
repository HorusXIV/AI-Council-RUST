import sqlite3

from notes import SCHEMA_VERSION, Note, add_note, get_note, list_notes, migrate


def test_fresh_database_has_current_version():
    connection = sqlite3.connect(":memory:")
    assert migrate(connection) == SCHEMA_VERSION
    assert connection.execute("PRAGMA user_version").fetchone()[0] == SCHEMA_VERSION


def test_add_and_get_note():
    connection = sqlite3.connect(":memory:")
    migrate(connection)
    note_id = add_note(connection, "Shopping", "Milk and bread", (" home ", "todo", "", "home"))
    assert get_note(connection, note_id) == Note(note_id, "Shopping", "Milk and bread", ("home", "todo"))
    assert get_note(connection, note_id + 1) is None


def test_list_notes_in_id_order():
    connection = sqlite3.connect(":memory:")
    migrate(connection)
    first = add_note(connection, "First")
    second = add_note(connection, "Second", tags=("work",))
    assert list_notes(connection) == [
        Note(first, "First", "", ()),
        Note(second, "Second", "", ("work",)),
    ]
