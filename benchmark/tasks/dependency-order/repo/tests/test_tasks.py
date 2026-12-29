import pytest

from taskorder import Task, format_tasks, parse_tasks


def test_parse_tasks():
    text = """
    # plan
    fetch:
    build: fetch, compile
    test: build
    """
    assert parse_tasks(text) == [
        Task("fetch"),
        Task("build", ("fetch", "compile")),
        Task("test", ("build",)),
    ]


def test_parse_tasks_rejects_missing_colon():
    with pytest.raises(ValueError) as error:
        parse_tasks("fetch\n")
    assert "line 1" in str(error.value)


def test_format_tasks_round_trip():
    tasks = [Task("fetch"), Task("build", ("fetch", "compile"))]
    assert format_tasks(tasks) == "fetch:\nbuild: fetch, compile\n"
    assert parse_tasks(format_tasks(tasks)) == tasks


def test_format_tasks_empty():
    assert format_tasks([]) == ""
