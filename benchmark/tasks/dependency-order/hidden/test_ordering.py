import pytest

from taskorder import Task, order


def test_independent_tasks_keep_input_order():
    tasks = [Task("write"), Task("test"), Task("deploy")]
    assert order(tasks) == ["write", "test", "deploy"]


def test_dependencies_come_before_dependents():
    tasks = [Task("deploy", ("test",)), Task("test", ("build",)), Task("build")]
    assert order(tasks) == ["build", "test", "deploy"]


def test_first_ready_task_in_input_order():
    tasks = [Task("a", ("c",)), Task("b"), Task("c")]
    assert order(tasks) == ["b", "c", "a"]


def test_diamond_with_independent_task():
    tasks = [
        Task("a"),
        Task("b", ("a",)),
        Task("c", ("a",)),
        Task("d", ("b", "c")),
        Task("e"),
    ]
    assert order(tasks) == ["a", "b", "c", "d", "e"]


def test_unknown_dependency_names_task_and_dependency():
    with pytest.raises(ValueError) as error:
        order([Task("build", ("fetch",))])
    message = str(error.value)
    assert "build" in message
    assert "fetch" in message


def test_self_dependency_is_cycle():
    with pytest.raises(ValueError) as error:
        order([Task("a", ("a",))])
    assert str(error.value) == "cycle: a"


def test_cycle_lists_tasks_in_dependency_order():
    tasks = [Task("a", ("b",)), Task("b", ("c",)), Task("c", ("a",)), Task("ok")]
    with pytest.raises(ValueError) as error:
        order(tasks)
    assert str(error.value) == "cycle: a -> b -> c"


def test_cycle_starts_at_first_task_in_input_order():
    tasks = [Task("c", ("a",)), Task("b", ("c",)), Task("a", ("b",))]
    with pytest.raises(ValueError) as error:
        order(tasks)
    assert str(error.value) == "cycle: c -> a -> b"


def test_cycle_message_excludes_tasks_outside_cycle():
    tasks = [Task("start", ("a",)), Task("a", ("b",)), Task("b", ("a",))]
    with pytest.raises(ValueError) as error:
        order(tasks)
    assert str(error.value) == "cycle: a -> b"


def test_accepts_any_iterable():
    assert order(Task(name, deps) for name, deps in [("b", ("a",)), ("a", ())]) == ["a", "b"]


def test_long_chain_without_recursion():
    count = 5000
    tasks = [
        Task(f"task{index}", (f"task{index - 1}",) if index else ())
        for index in reversed(range(count))
    ]
    assert order(tasks) == [f"task{index}" for index in range(count)]
