from src.checklist import format_steps


def test_numbers_steps():
    assert format_steps(["tag", "publish"]) == ["1. tag", "2. publish"]


def test_empty_list():
    assert format_steps([]) == []
