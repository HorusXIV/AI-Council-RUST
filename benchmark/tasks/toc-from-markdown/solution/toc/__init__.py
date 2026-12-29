"""Read Markdown headings and build a table of contents.

Headings use 1 to 6 `#` characters followed by a space. Each heading is
stored with its level and its text.
"""

import re
from dataclasses import dataclass

MAX_LEVEL = 6
INDENT = "  "
FENCE = "```"
_LINK = re.compile(r"\[([^\]]*)\]\([^)]*\)")


@dataclass(frozen=True)
class Heading:
    """A Markdown heading with its level and text."""

    level: int
    text: str


def headings(markdown: str) -> list[Heading]:
    """Return the headings of `markdown` in the order they appear."""
    found: list[Heading] = []
    in_code = False
    for line in markdown.splitlines():
        if line.startswith(FENCE):
            in_code = not in_code
            continue
        if in_code:
            continue
        level = 0
        while level < len(line) and line[level] == "#":
            level += 1
        if 1 <= level <= MAX_LEVEL and line[level : level + 1] == " ":
            text = line[level + 1 :].strip()
            found.append(Heading(level, text))
    return found


def format_entry(heading: Heading, anchor: str) -> str:
    """Return one Markdown list entry for `heading` and `anchor`.

    The entry is indented by two spaces for each level below the first.
    """
    indent = INDENT * (heading.level - 1)
    return f"{indent}- [{heading.text}](#{anchor})"


def _visible(text: str) -> str:
    while True:
        replaced = _LINK.sub(r"\1", text)
        if replaced == text:
            break
        text = replaced
    return text.replace("`", "")


def _slug(text: str) -> str:
    kept = "".join(char for char in text.lower() if char.isalnum() or char in " -_")
    return kept.replace(" ", "-")


def table_of_contents(markdown: str) -> str:
    """Return a Markdown list of links to the headings in `markdown`."""
    used: set[str] = set()
    lines: list[str] = []
    for heading in headings(markdown):
        label = _visible(heading.text)
        base = _slug(label)
        anchor = base
        suffix = 1
        while anchor in used:
            anchor = f"{base}-{suffix}"
            suffix += 1
        used.add(anchor)
        lines.append(format_entry(Heading(heading.level, label), anchor))
    return "\n".join(lines)
