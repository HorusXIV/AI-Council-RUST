"""Small in-memory caches."""

from collections import OrderedDict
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


class TTLCache:
    """A cache with a maximum size, least-recently-used eviction and a time to live."""

    def __init__(self, max_size: int, ttl: float, clock: Callable[[], float]) -> None:
        if max_size < 1:
            raise ValueError("max_size must be at least 1")
        if ttl <= 0:
            raise ValueError("ttl must be positive")
        self.max_size = max_size
        self.ttl = ttl
        self.clock = clock
        self._items: OrderedDict[Any, tuple[Any, float]] = OrderedDict()

    def _purge_expired(self, now: float) -> None:
        for key in [key for key, (_, expires_at) in self._items.items() if now >= expires_at]:
            del self._items[key]

    def get(self, key: Any, default: Any = None) -> Any:
        now = self.clock()
        entry = self._items.get(key)
        if entry is None:
            return default
        value, expires_at = entry
        if now >= expires_at:
            del self._items[key]
            return default
        self._items.move_to_end(key)
        return value

    def set(self, key: Any, value: Any) -> None:
        now = self.clock()
        if key in self._items:
            del self._items[key]
        else:
            self._purge_expired(now)
            while len(self._items) >= self.max_size:
                self._items.popitem(last=False)
        self._items[key] = (value, now + self.ttl)

    def delete(self, key: Any) -> None:
        self._items.pop(key, None)

    def clear(self) -> None:
        self._items.clear()

    def keys(self) -> list[Any]:
        now = self.clock()
        self._purge_expired(now)
        return list(self._items)

    def __len__(self) -> int:
        now = self.clock()
        self._purge_expired(now)
        return len(self._items)

    def __contains__(self, key: object) -> bool:
        now = self.clock()
        entry = self._items.get(key)
        if entry is None:
            return False
        if now >= entry[1]:
            del self._items[key]
            return False
        return True
