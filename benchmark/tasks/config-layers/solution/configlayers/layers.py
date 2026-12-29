"""Merging defaults, a file and environment variables."""

import json
import os
from collections.abc import Mapping
from copy import deepcopy
from typing import Any

from .errors import ConfigError
from .file import load_file


def _deep_copy(value: Any) -> Any:
    if isinstance(value, dict):
        return {key: _deep_copy(item) for key, item in value.items()}
    if isinstance(value, list):
        return [_deep_copy(item) for item in value]
    return deepcopy(value)


def _merge(base: dict[str, Any], layer: Mapping[str, Any]) -> dict[str, Any]:
    result = _deep_copy(base)
    for key, value in layer.items():
        if key in result and isinstance(result[key], dict) and isinstance(value, dict):
            result[key] = _merge(result[key], value)
        else:
            result[key] = _deep_copy(value)
    return result


def _convert(name: str, raw: str, current: Any) -> Any:
    if isinstance(current, bool):
        lowered = raw.lower()
        if lowered in {"true", "yes", "1"}:
            return True
        if lowered in {"false", "no", "0"}:
            return False
        raise ConfigError(f"invalid boolean for {name}: {raw!r}")
    if isinstance(current, int):
        try:
            return int(raw)
        except ValueError as error:
            raise ConfigError(f"invalid integer for {name}: {raw!r}") from error
    if isinstance(current, float):
        try:
            return float(raw)
        except ValueError as error:
            raise ConfigError(f"invalid number for {name}: {raw!r}") from error
    if isinstance(current, str):
        return raw
    if isinstance(current, list):
        try:
            value = json.loads(raw)
        except ValueError as error:
            raise ConfigError(f"invalid list for {name}: {raw!r}") from error
        if not isinstance(value, list):
            raise ConfigError(f"invalid list for {name}: {raw!r}")
        return value
    raise ConfigError(f"cannot set {name} from the environment")


def load_config(
    defaults: dict[str, Any],
    file_path: str | os.PathLike[str] | None = None,
    environ: Mapping[str, str] | None = None,
    prefix: str = "APP_",
) -> dict[str, Any]:
    """Merge defaults, an optional JSON file and prefixed environment variables."""
    result = _deep_copy(defaults)
    if file_path is not None:
        result = _merge(result, load_file(file_path))
    env = os.environ if environ is None else environ
    for name, raw in env.items():
        if not name.startswith(prefix):
            continue
        parts = [part.lower() for part in name[len(prefix) :].split("__")]
        if not parts or any(not part for part in parts):
            raise ConfigError(f"unknown environment variable: {name}")
        target: Any = result
        for part in parts[:-1]:
            if not isinstance(target, dict) or part not in target or not isinstance(target[part], dict):
                raise ConfigError(f"unknown environment variable: {name}")
            target = target[part]
        last = parts[-1]
        if not isinstance(target, dict) or last not in target:
            raise ConfigError(f"unknown environment variable: {name}")
        if isinstance(target[last], dict):
            raise ConfigError(f"environment variable points to a section: {name}")
        target[last] = _convert(name, raw, target[last])
    return result
