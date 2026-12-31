"""Accessing named sections of a configuration."""

from typing import Any

from .errors import ConfigError


def get_section(config: dict[str, Any], name: str) -> dict[str, Any]:
    """Return a dictionary section from `config`, or an empty dictionary if it is absent."""
    value = config.get(name)
    if value is None:
        return {}
    if not isinstance(value, dict):
        raise ConfigError(f"section {name} is not an object")
    return value
