import copy
import json

import pytest

from configlayers import ConfigError, load_config

DEFAULTS = {
    "name": "demo",
    "debug": False,
    "retries": 3,
    "timeout": 1.5,
    "tags": ["default"],
    "db": {"host": "localhost", "port": 5432, "pool": {"size": 5}},
}


def write_config(tmp_path, data):
    path = tmp_path / "config.json"
    path.write_text(json.dumps(data), encoding="utf-8")
    return path


def test_defaults_only_are_a_new_copy():
    result = load_config(DEFAULTS, environ={})
    assert result == DEFAULTS
    result["db"]["pool"]["size"] = 99
    result["tags"].append("changed")
    assert DEFAULTS["db"]["pool"]["size"] == 5
    assert DEFAULTS["tags"] == ["default"]


def test_file_merges_nested_dicts(tmp_path):
    file = write_config(tmp_path, {"db": {"port": 6000, "pool": {"size": 10}}, "name": "from-file"})
    result = load_config(DEFAULTS, file_path=file, environ={})
    assert result["db"] == {"host": "localhost", "port": 6000, "pool": {"size": 10}}
    assert result["name"] == "from-file"
    assert result["retries"] == 3


def test_file_replaces_lists(tmp_path):
    file = write_config(tmp_path, {"tags": ["file", "list"]})
    result = load_config(DEFAULTS, file_path=file, environ={})
    assert result["tags"] == ["file", "list"]


def test_environment_nested_override_and_custom_prefix():
    environ = {"APP_DB__PORT": "6001", "APP_NAME": "env", "OTHER": "ignored"}
    result = load_config(DEFAULTS, environ=environ, prefix="APP_")
    assert result["db"]["port"] == 6001
    assert result["db"]["host"] == "localhost"
    assert result["name"] == "env"
    custom = load_config({"value": "x"}, environ={"SVC_VALUE": "y", "APP_VALUE": "z"}, prefix="SVC_")
    assert custom == {"value": "y"}


def test_environment_three_layers_and_types(tmp_path):
    file = write_config(tmp_path, {"db": {"port": 6000}, "debug": True, "retries": 4})
    environ = {
        "APP_DB__PORT": "7000",
        "APP_DEBUG": "false",
        "APP_RETRIES": "7",
        "APP_TIMEOUT": "2.25",
        "APP_TAGS": '["one", "two"]',
        "APP_NAME": "final",
    }
    result = load_config(DEFAULTS, file_path=file, environ=environ)
    assert result["db"]["port"] == 7000
    assert type(result["db"]["port"]) is int
    assert result["debug"] is False
    assert result["retries"] == 7
    assert result["timeout"] == 2.25
    assert result["tags"] == ["one", "two"]
    assert result["name"] == "final"


@pytest.mark.parametrize(
    ("raw", "expected"),
    [("true", True), ("TRUE", True), ("yes", True), ("1", True), ("false", False), ("False", False), ("no", False), ("0", False)],
)
def test_boolean_environment_values(raw, expected):
    result = load_config({"flag": True}, environ={"APP_FLAG": raw})
    assert result["flag"] is expected


def test_unknown_environment_variable_names_it():
    with pytest.raises(ConfigError) as error:
        load_config(DEFAULTS, environ={"APP_DB__USER": "root"})
    assert "APP_DB__USER" in str(error.value)
    with pytest.raises(ConfigError) as error:
        load_config(DEFAULTS, environ={"APP_DB__POOL__SIZE__X": "1"})
    assert "APP_DB__POOL__SIZE__X" in str(error.value)


def test_environment_targeting_a_section_is_an_error():
    with pytest.raises(ValueError) as error:
        load_config(DEFAULTS, environ={"APP_DB": "value"})
    assert "APP_DB" in str(error.value)


@pytest.mark.parametrize(
    ("name", "value"),
    [
        ("APP_DEBUG", "maybe"),
        ("APP_RETRIES", "many"),
        ("APP_TIMEOUT", "soon"),
        ("APP_TAGS", '{"a": 1}'),
        ("APP_TAGS", "not-json"),
    ],
)
def test_invalid_environment_value_names_variable(name, value):
    with pytest.raises(ValueError) as error:
        load_config(DEFAULTS, environ={name: value})
    assert name in str(error.value)


def test_inputs_are_not_changed(tmp_path):
    file = write_config(tmp_path, {"db": {"port": 6000}, "tags": ["file"]})
    defaults = copy.deepcopy(DEFAULTS)
    environ = {"APP_DB__PORT": "7001"}
    result = load_config(DEFAULTS, file_path=file, environ=environ)
    assert DEFAULTS == defaults
    assert environ == {"APP_DB__PORT": "7001"}
    result["db"]["host"] = "changed"
    result["tags"].append("changed")
    result["db"]["pool"]["size"] = 0
    assert DEFAULTS["db"]["host"] == "localhost"
    assert DEFAULTS["tags"] == ["default"]
    assert DEFAULTS["db"]["pool"]["size"] == 5
