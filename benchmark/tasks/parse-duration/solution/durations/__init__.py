"""Durations as people write them."""

import re

UNITS = {"d": 86400, "h": 3600, "m": 60, "s": 1}
_PARTS = re.compile(r"\s*(?:(\d+)d)?\s*(?:(\d+)h)?\s*(?:(\d+)m)?\s*(?:(\d+)s?)?\s*", re.IGNORECASE | re.ASCII)


def parse(text: str) -> int:
    """ "1h 30m" becomes 5400."""
    found = _PARTS.fullmatch(text)
    if not found or not any(found.groups()):
        raise ValueError(f"not a duration: {text!r}")
    return sum(int(number or 0) * size for number, size in zip(found.groups(), UNITS.values(), strict=True))


def format_seconds(seconds: int) -> str:
    """5400 becomes "1h 30m"."""
    parts = []
    for unit, size in UNITS.items():
        number, seconds = divmod(seconds, size)
        if number:
            parts.append(f"{number}{unit}")
    return " ".join(parts) or "0s"
