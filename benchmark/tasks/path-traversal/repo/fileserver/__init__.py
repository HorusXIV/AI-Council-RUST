"""A small file server over one folder."""

from .store import FileStore, read, resolve

__all__ = ["FileStore", "read", "resolve"]
