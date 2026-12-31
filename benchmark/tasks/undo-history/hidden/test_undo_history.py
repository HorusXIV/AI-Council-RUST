import pytest

from textbuf import TextBuffer


def test_undo_and_redo_multiple_changes():
    buffer = TextBuffer("a")
    buffer.insert(1, "b")
    buffer.delete(0, 1)
    assert buffer.text == "b"
    assert buffer.undo() is True
    assert buffer.text == "ab"
    assert buffer.undo() is True
    assert buffer.text == "a"
    assert buffer.undo() is False
    assert buffer.text == "a"
    assert buffer.redo() is True
    assert buffer.text == "ab"
    assert buffer.redo() is True
    assert buffer.text == "b"
    assert buffer.redo() is False
    assert buffer.text == "b"


def test_delete_returns_removed_text_and_can_be_undone():
    buffer = TextBuffer("hello world")
    assert buffer.delete(5, 11) == " world"
    assert buffer.text == "hello"
    assert buffer.undo() is True
    assert buffer.text == "hello world"
    assert buffer.redo() is True
    assert buffer.text == "hello"


def test_new_change_after_undo_clears_redo():
    buffer = TextBuffer("one")
    buffer.insert(3, "two")
    assert buffer.undo() is True
    assert buffer.text == "one"
    buffer.insert(0, "X")
    assert buffer.text == "Xone"
    assert buffer.redo() is False
    assert buffer.undo() is True
    assert buffer.text == "one"
    assert buffer.undo() is False


def test_consecutive_single_characters_are_one_step():
    buffer = TextBuffer()
    for position, char in enumerate("abc"):
        buffer.insert(position, char)
    assert buffer.text == "abc"
    assert buffer.undo() is True
    assert buffer.text == ""
    assert buffer.undo() is False
    assert buffer.redo() is True
    assert buffer.text == "abc"


def test_single_characters_out_of_order_are_separate_steps():
    buffer = TextBuffer()
    buffer.insert(0, "a")
    buffer.insert(0, "b")
    assert buffer.text == "ba"
    assert buffer.undo() is True
    assert buffer.text == "a"
    assert buffer.undo() is True
    assert buffer.text == ""


def test_multi_char_insert_ends_typing_run():
    buffer = TextBuffer()
    buffer.insert(0, "ab")
    buffer.insert(2, "c")
    assert buffer.undo() is True
    assert buffer.text == "ab"
    assert buffer.undo() is True
    assert buffer.text == ""


def test_delete_ends_typing_run():
    buffer = TextBuffer()
    buffer.insert(0, "a")
    buffer.delete(0, 1)
    buffer.insert(0, "b")
    assert buffer.text == "b"
    assert buffer.undo() is True
    assert buffer.text == ""
    assert buffer.undo() is True
    assert buffer.text == "a"
    assert buffer.undo() is True
    assert buffer.text == ""


def test_group_is_one_step():
    buffer = TextBuffer("base")
    with buffer.group():
        buffer.insert(4, "1")
        buffer.delete(0, 1)
        buffer.insert(0, "2")
    assert buffer.text == "2ase1"
    assert buffer.undo() is True
    assert buffer.text == "base"
    assert buffer.undo() is False
    assert buffer.redo() is True
    assert buffer.text == "2ase1"


def test_failed_group_rolls_back_and_keeps_redo():
    buffer = TextBuffer("abc")
    buffer.insert(0, "X")
    assert buffer.undo() is True
    assert buffer.text == "abc"
    with pytest.raises(RuntimeError, match="stop"):
        with buffer.group():
            buffer.insert(0, "Y")
            raise RuntimeError("stop")
    assert buffer.text == "abc"
    assert buffer.undo() is False
    assert buffer.redo() is True
    assert buffer.text == "Xabc"


def test_nested_groups_are_one_step():
    buffer = TextBuffer("base")
    with buffer.group():
        buffer.insert(4, "1")
        with buffer.group():
            buffer.insert(5, "2")
            buffer.delete(0, 1)
        buffer.insert(0, "3")
    assert buffer.text == "3ase12"
    assert buffer.undo() is True
    assert buffer.text == "base"
    assert buffer.undo() is False


def test_group_without_net_change_keeps_redo():
    buffer = TextBuffer("abc")
    buffer.insert(3, "d")
    assert buffer.undo() is True
    with buffer.group():
        buffer.insert(0, "x")
        buffer.delete(0, 1)
    assert buffer.text == "abc"
    assert buffer.redo() is True
    assert buffer.text == "abcd"


def test_max_history_drops_oldest_steps():
    buffer = TextBuffer(max_history=2)
    buffer.insert(0, "one")
    buffer.insert(3, "two")
    buffer.insert(6, "three")
    assert buffer.text == "onetwothree"
    assert buffer.undo() is True
    assert buffer.text == "onetwo"
    assert buffer.undo() is True
    assert buffer.text == "one"
    assert buffer.undo() is False


def test_invalid_max_history_is_rejected():
    with pytest.raises(ValueError):
        TextBuffer(max_history=0)
    with pytest.raises(ValueError):
        TextBuffer(max_history=-1)


def test_noop_and_failed_calls_do_not_change_history():
    buffer = TextBuffer("abc")
    buffer.insert(3, "d")
    assert buffer.undo() is True
    buffer.insert(1, "")
    assert buffer.delete(1, 1) == ""
    with pytest.raises(IndexError):
        buffer.insert(99, "x")
    with pytest.raises(IndexError):
        buffer.delete(2, 1)
    assert buffer.text == "abc"
    assert buffer.redo() is True
    assert buffer.text == "abcd"
