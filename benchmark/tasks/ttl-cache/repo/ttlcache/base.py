"""Small in-memory caches."""

from collections.abc import Callable
from typing import Any


class Cache:
    """A mapping with a maximum size; the oldest inserted key is removed first."""

    def __init__(self, max_size: int) -> None:
        if max_size < 1:
            raise ValueError("max_size must be at least 1")
        self.max_size = max_size
        self._items: dict[Any, Any] = {}

    def get(self, key: Any, default: Any = None) -> Any:
        return self._items.get(key, default)

    def set(self, key: Any, value: Any) -> None:
        if key not in self._items and len(self._items) >= self.max_size:
            oldest = next(iter(self._items))
            del self._items[oldest]
        self._items[key] = value

    def delete(self, key: Any) -> None:
        self._items.pop(key, None)

    def clear(self) -> None:
        self._items.clear()

    def keys(self) -> list[Any]:
        return list(self._items)

    def items(self) -> list[tuple[Any, Any]]:
        return list(self._items.items())

    def __len__(self) -> int:
        return len(self._items)

    def __contains__(self, key: object) -> bool:
        return key in self._items


Clock = Callable[[], float]
