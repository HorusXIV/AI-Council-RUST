"""A small SQLite notes store."""

from .migrations import SCHEMA_VERSION, migrate
from .store import Note, add_note, get_note, list_notes

__all__ = ["Note", "SCHEMA_VERSION", "add_note", "get_note", "list_notes", "migrate"]
