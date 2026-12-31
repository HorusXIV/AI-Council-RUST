"""A small text buffer with insert and delete."""


class TextBuffer:
    """A mutable text buffer addressed by 0-based positions."""

    def __init__(self, text: str = "") -> None:
        self._text = text

    @property
    def text(self) -> str:
        """The current content."""
        return self._text

    def insert(self, position: int, text: str) -> None:
        """Insert `text` at `position`."""
        if not 0 <= position <= len(self._text):
            raise IndexError(position)
        self._text = self._text[:position] + text + self._text[position:]

    def delete(self, start: int, end: int) -> str:
        """Delete the text from `start` to `end` and return it."""
        if not 0 <= start <= end <= len(self._text):
            raise IndexError((start, end))
        removed = self._text[start:end]
        self._text = self._text[:start] + self._text[end:]
        return removed
