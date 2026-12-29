import pytest

from configlayers import ConfigError, get_section, load_file, save_file


def test_save_and_load(tmp_path):
    path = tmp_path / "config.json"
    data = {"name": "demo", "db": {"port": 5432}, "tags": ["a", "b"]}
    save_file(path, data)
    assert load_file(path) == data


def test_load_missing_file(tmp_path):
    with pytest.raises(ConfigError):
        load_file(tmp_path / "missing.json")


def test_load_invalid_json(tmp_path):
    path = tmp_path / "bad.json"
    path.write_text("{not json", encoding="utf-8")
    with pytest.raises(ConfigError):
        load_file(path)


def test_load_must_be_object(tmp_path):
    path = tmp_path / "list.json"
    path.write_text("[1, 2]", encoding="utf-8")
    with pytest.raises(ConfigError):
        load_file(path)


def test_get_section():
    assert get_section({"db": {"port": 1}}, "db") == {"port": 1}
    assert get_section({"db": {"port": 1}}, "missing") == {}
    with pytest.raises(ConfigError):
        get_section({"db": "not-an-object"}, "db")
