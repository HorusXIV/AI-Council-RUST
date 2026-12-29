"""Durations as people write them."""

UNITS = {"d": 86400, "h": 3600, "m": 60, "s": 1}


def format_seconds(seconds: int) -> str:
    """5400 becomes "1h 30m"."""
    parts = []
    for unit, size in UNITS.items():
        number, seconds = divmod(seconds, size)
        if number:
            parts.append(f"{number}{unit}")
    return " ".join(parts) or "0s"
