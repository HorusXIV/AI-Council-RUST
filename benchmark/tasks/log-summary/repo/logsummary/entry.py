"""Parsing lines of the application log format."""

import re
from dataclasses import dataclass
from datetime import datetime

LEVELS = ("DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL")
_TIMESTAMP = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}")
_COMPONENT = re.compile(r"[A-Za-z0-9_.-]+")


@dataclass(frozen=True)
class LogEntry:
    """One parsed log line."""

    timestamp: str
    level: str
    component: str
    message: str

    @property
    def hour(self) -> str:
        """The hour bucket this entry belongs to."""
        return self.timestamp[:13]


def parse_line(line: str) -> LogEntry:
    """Parse one line or raise ValueError if it does not fit the format."""
    text = line.rstrip("\r\n")
    parts = text.split(maxsplit=3)
    if len(parts) != 4:
        raise ValueError(f"not a log line: {line!r}")
    timestamp, level, component, message = parts
    if not _TIMESTAMP.fullmatch(timestamp):
        raise ValueError(f"bad timestamp: {timestamp!r}")
    try:
        datetime.strptime(timestamp, "%Y-%m-%dT%H:%M:%S")
    except ValueError as error:
        raise ValueError(f"bad timestamp: {timestamp!r}") from error
    if level not in LEVELS:
        raise ValueError(f"unknown level: {level!r}")
    if not _COMPONENT.fullmatch(component):
        raise ValueError(f"bad component: {component!r}")
    return LogEntry(timestamp, level, component, message)
