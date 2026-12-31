"""Reading and writing configuration files."""

import json
from pathlib import Path
from typing import Any

from .errors import ConfigError


def load_file(path: str | Path) -> dict[str, Any]:
    """Read a JSON object from `path`."""
    try:
        text = Path(path).read_text(encoding="utf-8")
    except OSError as error:
        raise ConfigError(f"cannot read config file {path}: {error}") from error
    try:
        data = json.loads(text)
    except ValueError as error:
        raise ConfigError(f"invalid JSON in config file {path}: {error}") from error
    if not isinstance(data, dict):
        raise ConfigError(f"config file {path} must contain an object")
    return data


def save_file(path: str | Path, data: dict[str, Any]) -> None:
    """Write `data` as JSON to `path`."""
    Path(path).write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
