"""A small text buffer with undo and redo."""

from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass


@dataclass
class _Step:
    before: str
    after: str
    kind: str
    typing_end: int | None = None


class TextBuffer:
    """A mutable text buffer addressed by 0-based positions."""

    def __init__(self, text: str = "", max_history: int = 100) -> None:
        if max_history < 1:
            raise ValueError("max_history must be at least 1")
        self._text = text
        self._max_history = max_history
        self._undo: list[_Step] = []
        self._redo: list[_Step] = []
        self._group_depth = 0
        self._typing_open = False

    @property
    def text(self) -> str:
        """The current content."""
        return self._text

    def insert(self, position: int, text: str) -> None:
        """Insert `text` at `position`."""
        if not 0 <= position <= len(self._text):
            raise IndexError(position)
        if not text:
            return
        new_text = self._text[:position] + text + self._text[position:]
        if self._group_depth:
            self._text = new_text
            return
        if (
            len(text) == 1
            and self._typing_open
            and self._undo
            and self._undo[-1].kind == "typing"
            and self._undo[-1].typing_end == position
            and self._undo[-1].after == self._text
        ):
            step = self._undo[-1]
            step.after = new_text
            step.typing_end = position + 1
        else:
            self._redo.clear()
            typing = len(text) == 1
            self._push(
                _Step(
                    before=self._text,
                    after=new_text,
                    kind="typing" if typing else "insert",
                    typing_end=position + 1 if typing else None,
                )
            )
            self._typing_open = typing
        self._text = new_text

    def delete(self, start: int, end: int) -> str:
        """Delete the text from `start` to `end` and return it."""
        if not 0 <= start <= end <= len(self._text):
            raise IndexError((start, end))
        removed = self._text[start:end]
        if start == end:
            return ""
        new_text = self._text[:start] + self._text[end:]
        self._typing_open = False
        if self._group_depth:
            self._text = new_text
            return removed
        self._redo.clear()
        self._push(_Step(before=self._text, after=new_text, kind="delete"))
        self._text = new_text
        return removed

    def undo(self) -> bool:
        """Undo the most recent change, if there is one."""
        if not self._undo:
            return False
        step = self._undo.pop()
        self._redo.append(step)
        self._text = step.before
        self._typing_open = False
        return True

    def redo(self) -> bool:
        """Redo the most recently undone change, if there is one."""
        if not self._redo:
            return False
        step = self._redo.pop()
        self._undo.append(step)
        self._text = step.after
        self._typing_open = False
        return True

    @contextmanager
    def group(self) -> Iterator[None]:
        """Make the changes in the block one undo step, or revert them on error."""
        if self._group_depth == 0:
            before = self._text
        self._group_depth += 1
        self._typing_open = False
        try:
            yield
        except BaseException:
            self._group_depth -= 1
            if self._group_depth == 0:
                self._text = before
            raise
        else:
            self._group_depth -= 1
            if self._group_depth == 0 and self._text != before:
                self._redo.clear()
                self._push(_Step(before=before, after=self._text, kind="group"))

    def _push(self, step: _Step) -> None:
        self._undo.append(step)
        if len(self._undo) > self._max_history:
            del self._undo[0]
