"""Read Markdown headings and build a table of contents.

Headings use 1 to 6 `#` characters followed by a space. Each heading is
stored with its level and its text.
"""

from dataclasses import dataclass

MAX_LEVEL = 6
INDENT = "  "


@dataclass(frozen=True)
class Heading:
    """A Markdown heading with its level and text."""

    level: int
    text: str


def headings(markdown: str) -> list[Heading]:
    """Return the headings of `markdown` in the order they appear."""
    found: list[Heading] = []
    for line in markdown.splitlines():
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
