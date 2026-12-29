"""JSON Pointer paths as described in RFC 6901."""

from collections.abc import Sequence


def escape_key(key: str) -> str:
    """Escape one key for a JSON Pointer."""
    return key.replace("~", "~0").replace("/", "~1")


def unescape_key(text: str) -> str:
    """Undo escape_key."""
    result = []
    index = 0
    while index < len(text):
        character = text[index]
        if character != "~":
            result.append(character)
            index += 1
            continue
        if index + 1 >= len(text) or text[index + 1] not in "01":
            raise ValueError(f"invalid escape in path key: {text!r}")
        result.append("~" if text[index + 1] == "0" else "/")
        index += 2
    return "".join(result)


def format_path(parts: Sequence[str | int]) -> str:
    """Turn ["a/b", 0] into "/a~1b/0"."""
    return "".join("/" + escape_key(str(part)) for part in parts)


def parse_path(path: str) -> list[str]:
    """Turn "/a~1b/0" into ["a/b", "0"]."""
    if path == "":
        return []
    if not path.startswith("/"):
        raise ValueError(f"path must be empty or start with '/': {path!r}")
    return [unescape_key(part) for part in path[1:].split("/")]
