"""Computing and applying lists of JSON changes."""

from copy import deepcopy
from typing import Any

from json_diff.pointer import format_path, parse_path


def _is_number(value: Any) -> bool:
    return isinstance(value, int | float) and not isinstance(value, bool)


def _equal(left: Any, right: Any) -> bool:
    if _is_number(left) and _is_number(right):
        return left == right
    if type(left) is not type(right):
        return False
    if isinstance(left, dict):
        return left.keys() == right.keys() and all(_equal(left[key], right[key]) for key in left)
    if isinstance(left, list):
        return len(left) == len(right) and all(_equal(a, b) for a, b in zip(left, right, strict=True))
    return left == right


def diff(left: Any, right: Any) -> list[dict[str, Any]]:
    """Return the changes that turn left into right."""
    changes: list[dict[str, Any]] = []
    _diff(left, right, [], changes)
    return changes


def _diff(left: Any, right: Any, parts: list[str | int], changes: list[dict[str, Any]]) -> None:
    if _equal(left, right):
        return
    if isinstance(left, dict) and isinstance(right, dict):
        for key in sorted(left.keys() | right.keys()):
            child = [*parts, key]
            if key not in left:
                changes.append({"op": "add", "path": format_path(child), "value": deepcopy(right[key])})
            elif key not in right:
                changes.append({"op": "remove", "path": format_path(child)})
            else:
                _diff(left[key], right[key], child, changes)
        return
    if isinstance(left, list) and isinstance(right, list):
        common = min(len(left), len(right))
        for index in range(common):
            _diff(left[index], right[index], [*parts, index], changes)
        if len(right) > len(left):
            for index in range(len(left), len(right)):
                changes.append({"op": "add", "path": format_path([*parts, index]), "value": deepcopy(right[index])})
        else:
            for index in range(len(left) - 1, len(right) - 1, -1):
                changes.append({"op": "remove", "path": format_path([*parts, index])})
        return
    changes.append({"op": "replace", "path": format_path(parts), "value": deepcopy(right)})


def _index(part: str, length: int, *, allow_end: bool) -> int:
    if not part.isascii() or not part.isdigit() or (len(part) > 1 and part[0] == "0"):
        raise ValueError(f"not a list index: {part!r}")
    index = int(part)
    if index > length - (0 if allow_end else 1):
        raise ValueError(f"list index out of range: {part!r}")
    return index


def _parent(current: Any, parts: list[str], path: str) -> tuple[Any, str]:
    node = current
    for part in parts[:-1]:
        if isinstance(node, dict):
            if part not in node:
                raise ValueError(f"path does not exist: {path!r}")
            node = node[part]
        elif isinstance(node, list):
            node = node[_index(part, len(node), allow_end=False)]
        else:
            raise ValueError(f"path does not exist: {path!r}")
    return node, parts[-1]


def _replace(current: Any, parts: list[str], value: Any, path: str) -> Any:
    if not parts:
        return value
    parent, key = _parent(current, parts, path)
    if isinstance(parent, dict):
        if key not in parent:
            raise ValueError(f"path does not exist: {path!r}")
        parent[key] = value
    elif isinstance(parent, list):
        parent[_index(key, len(parent), allow_end=False)] = value
    else:
        raise ValueError(f"path does not exist: {path!r}")
    return current


def _add(current: Any, parts: list[str], value: Any, path: str) -> Any:
    if not parts:
        raise ValueError("cannot add the root value")
    parent, key = _parent(current, parts, path)
    if isinstance(parent, dict):
        parent[key] = value
    elif isinstance(parent, list):
        parent.insert(_index(key, len(parent), allow_end=True), value)
    else:
        raise ValueError(f"path does not exist: {path!r}")
    return current


def _remove(current: Any, parts: list[str], path: str) -> Any:
    if not parts:
        raise ValueError("cannot remove the root value")
    parent, key = _parent(current, parts, path)
    if isinstance(parent, dict):
        if key not in parent:
            raise ValueError(f"path does not exist: {path!r}")
        del parent[key]
    elif isinstance(parent, list):
        del parent[_index(key, len(parent), allow_end=False)]
    else:
        raise ValueError(f"path does not exist: {path!r}")
    return current


def apply(value: Any, changes: list[dict[str, Any]]) -> Any:
    """Return a new value with the changes applied in order."""
    result = deepcopy(value)
    for change in changes:
        if not isinstance(change, dict) or "op" not in change or "path" not in change:
            raise ValueError(f"not a change: {change!r}")
        op = change["op"]
        path = change["path"]
        if not isinstance(path, str):
            raise ValueError(f"not a path: {path!r}")
        parts = parse_path(path)
        if op == "replace":
            if "value" not in change:
                raise ValueError(f"replace needs a value: {change!r}")
            result = _replace(result, parts, deepcopy(change["value"]), path)
        elif op == "add":
            if "value" not in change:
                raise ValueError(f"add needs a value: {change!r}")
            result = _add(result, parts, deepcopy(change["value"]), path)
        elif op == "remove":
            result = _remove(result, parts, path)
        else:
            raise ValueError(f"unknown operation: {op!r}")
    return result
