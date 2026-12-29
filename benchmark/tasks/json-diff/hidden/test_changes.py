import copy

import pytest

from json_diff import apply, diff


def test_diff_equal():
    assert diff({"a": 1, "b": [1, 2]}, {"a": 1, "b": [1, 2]}) == []
    assert diff(True, True) == []
    assert diff(1, 1.0) == []


def test_diff_bool_and_number():
    assert diff(True, 1) == [{"op": "replace", "path": "", "value": 1}]
    assert diff(1, True) == [{"op": "replace", "path": "", "value": True}]
    assert diff({"flag": False}, {"flag": 0}) == [{"op": "replace", "path": "/flag", "value": 0}]


def test_missing_key_is_not_null():
    assert diff({}, {"a": None}) == [{"op": "add", "path": "/a", "value": None}]
    assert diff({"a": None}, {}) == [{"op": "remove", "path": "/a"}]
    assert diff({"a": None}, {"a": None}) == []


def test_keys_with_slashes_and_tildes():
    left = {"a/b": 1, "c~d": 2, "e~/f": {"g/h": 3}}
    right = {"a/b": 4, "c~d": 2, "e~/f": {"g/h": 5}}
    changes = diff(left, right)
    assert changes == [
        {"op": "replace", "path": "/a~1b", "value": 4},
        {"op": "replace", "path": "/e~0~1f/g~1h", "value": 5},
    ]
    assert apply(left, changes) == right


def test_lists_get_longer():
    changes = diff([1, 2], [1, 5, 3, 4])
    assert changes == [
        {"op": "replace", "path": "/1", "value": 5},
        {"op": "add", "path": "/2", "value": 3},
        {"op": "add", "path": "/3", "value": 4},
    ]
    assert apply([1, 2], changes) == [1, 5, 3, 4]


def test_lists_get_shorter():
    left = {"items": [1, 2, 3, {"x": 1}]}
    right = {"items": [1]}
    changes = diff(left, right)
    assert changes == [
        {"op": "remove", "path": "/items/3"},
        {"op": "remove", "path": "/items/2"},
        {"op": "remove", "path": "/items/1"},
    ]
    assert apply(left, changes) == right


def test_nested_change_and_type_change():
    left = {"a": [{"b": 1}, [1, 2]], "c": {"d": 1}}
    right = {"a": [{"b": 2}, [1]], "c": [1]}
    changes = diff(left, right)
    assert changes == [
        {"op": "replace", "path": "/a/0/b", "value": 2},
        {"op": "remove", "path": "/a/1/1"},
        {"op": "replace", "path": "/c", "value": [1]},
    ]
    assert apply(left, changes) == right


def test_sorted_key_order():
    left = {"b": 1, "a": 1, "d": 1}
    right = {"a": 2, "b": 1, "c": 3, "d": 4}
    changes = diff(left, right)
    assert changes == [
        {"op": "replace", "path": "/a", "value": 2},
        {"op": "add", "path": "/c", "value": 3},
        {"op": "replace", "path": "/d", "value": 4},
    ]
    assert apply(left, changes) == right


def test_diff_does_not_change_inputs_and_copies_values():
    left = {"a": [1], "b": {"x": 1}}
    right = {"a": [1], "b": {"x": 2}, "c": {"y": 3}}
    before_left = copy.deepcopy(left)
    before_right = copy.deepcopy(right)
    changes = diff(left, right)
    assert left == before_left
    assert right == before_right
    changes[1]["value"]["y"] = 99
    assert right["c"]["y"] == 3


def test_apply_does_not_change_inputs_or_alias_result():
    value = {"a": 1, "b": [1, 2]}
    changes = [{"op": "replace", "path": "/a", "value": 5}, {"op": "add", "path": "/b/1", "value": 7}]
    before_value = copy.deepcopy(value)
    before_changes = copy.deepcopy(changes)
    result = apply(value, changes)
    assert result == {"a": 5, "b": [1, 7, 2]}
    assert value == before_value
    assert changes == before_changes
    result["b"].append(8)
    assert value == before_value
    assert changes == before_changes


def test_apply_root_replace_and_remove():
    assert apply([1, 2], [{"op": "replace", "path": "", "value": {"a": 1}}]) == {"a": 1}
    assert apply({"a": 1, "b": 2}, [{"op": "remove", "path": "/a"}]) == {"b": 2}
    assert apply({"a": 1}, [{"op": "add", "path": "/a", "value": 2}]) == {"a": 2}


def test_apply_list_add_and_index_zero():
    assert apply([1, 2], [{"op": "add", "path": "/0", "value": 0}]) == [0, 1, 2]
    assert apply([1, 2], [{"op": "add", "path": "/2", "value": 3}]) == [1, 2, 3]


@pytest.mark.parametrize(
    "changes",
    [
        [{"op": "move", "path": "/a"}],
        [{"op": "replace", "path": "a", "value": 1}],
        [{"op": "replace", "path": "/missing", "value": 1}],
        [{"op": "remove", "path": ""}],
        [{"op": "add", "path": "", "value": 1}],
        [{"op": "remove", "path": "/a/5"}],
        [{"op": "add", "path": "/a/01", "value": 1}],
        [{"op": "remove", "path": "/a/-1"}],
    ],
)
def test_apply_errors(changes):
    with pytest.raises(ValueError):
        apply({"a": [1, 2]}, changes)
