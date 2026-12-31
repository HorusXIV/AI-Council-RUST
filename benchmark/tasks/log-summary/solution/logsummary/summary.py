"""Counting errors in log files."""

import json
from collections import Counter
from collections.abc import Iterable
from dataclasses import dataclass, field
from pathlib import Path

from .entry import parse_line


@dataclass
class Summary:
    """The result of summarising a log file."""

    errors_by_hour: dict[str, int] = field(default_factory=dict)
    errors_by_component: dict[str, int] = field(default_factory=dict)
    malformed: int = 0


def summarize_lines(lines: Iterable[str]) -> Summary:
    """Count ERROR lines in an iterable of lines."""
    hours: Counter[str] = Counter()
    components: Counter[str] = Counter()
    malformed = 0
    for line in lines:
        try:
            entry = parse_line(line)
        except ValueError:
            malformed += 1
            continue
        if entry.level == "ERROR":
            hours[entry.hour] += 1
            components[entry.component] += 1
    return Summary(
        errors_by_hour=dict(sorted(hours.items())),
        errors_by_component=dict(sorted(components.items())),
        malformed=malformed,
    )


def summarize_file(path: str | Path) -> Summary:
    """Read `path` line by line and count its ERROR lines."""
    with open(path, encoding="utf-8") as file:
        return summarize_lines(file)


def render_table(summary: Summary) -> str:
    """Format a summary as plain text."""
    lines = ["hours:"]
    lines.extend(f"  {hour} {count}" for hour, count in sorted(summary.errors_by_hour.items()))
    lines.append("components:")
    lines.extend(f"  {component} {count}" for component, count in sorted(summary.errors_by_component.items()))
    lines.append(f"malformed: {summary.malformed}")
    return "\n".join(lines) + "\n"


def as_dict(summary: Summary) -> dict[str, object]:
    """Format a summary for JSON output."""
    return {
        "errors_by_hour": dict(sorted(summary.errors_by_hour.items())),
        "errors_by_component": dict(sorted(summary.errors_by_component.items())),
        "malformed": summary.malformed,
    }


def render_json(summary: Summary) -> str:
    """Format a summary as one line of JSON."""
    return json.dumps(as_dict(summary), sort_keys=True)
