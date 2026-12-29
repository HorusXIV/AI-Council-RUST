import pytest

from textbuf import TextBuffer


def test_starts_with_text():
    assert TextBuffer().text == ""
    assert TextBuffer("hello").text == "hello"


def test_insert():
    buffer = TextBuffer("hello")
    buffer.insert(0, "> ")
    buffer.insert(7, "!")
    assert buffer.text == "> hello!"
    with pytest.raises(IndexError):
        buffer.insert(-1, "x")
    with pytest.raises(IndexError):
        buffer.insert(9, "x")


def test_delete():
    buffer = TextBuffer("hello world")
    assert buffer.delete(5, 11) == " world"
    assert buffer.text == "hello"
    assert buffer.delete(2, 2) == ""
    with pytest.raises(IndexError):
        buffer.delete(3, 2)
    with pytest.raises(IndexError):
        buffer.delete(0, 10)
