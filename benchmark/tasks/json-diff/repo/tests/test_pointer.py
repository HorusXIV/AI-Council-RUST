import pytest

from json_diff import escape_key, format_path, parse_path, unescape_key


def test_escape_and_unescape():
    assert escape_key("a/b~c") == "a~1b~0c"
    assert unescape_key("a~1b~0c") == "a/b~c"


def test_format_and_parse():
    path = format_path(["a/b", "c~d", 0, ""])
    assert path == "/a~1b/c~0d/0/"
    assert parse_path(path) == ["a/b", "c~d", "0", ""]
    assert parse_path("") == []


def test_invalid_pointer():
    with pytest.raises(ValueError):
        parse_path("a")
    with pytest.raises(ValueError):
        unescape_key("a~2b")
