"""Schema migrations for the notes database."""

import sqlite3

SCHEMA_VERSION = 1

_V1 = """
CREATE TABLE notes (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    tags TEXT NOT NULL DEFAULT ''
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
    return version
