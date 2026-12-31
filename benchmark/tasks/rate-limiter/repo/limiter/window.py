"""A fixed window counter."""

import math
from collections.abc import Callable


class FixedWindowLimiter:
    """Allows up to `limit` calls per key in each window of `seconds`."""

    def __init__(self, limit: int, seconds: float, clock: Callable[[], float]) -> None:
        if limit < 1 or seconds <= 0:
            raise ValueError("limit and seconds must be positive")
        self.limit = limit
        self.seconds = seconds
        self.clock = clock
        self._windows: dict[str, tuple[int, int]] = {}

    def allow(self, key: str) -> bool:
        now = self.clock()
        window = math.floor(now / self.seconds)
        index, count = self._windows.get(key, (window, 0))
        if index != window:
            index, count = window, 0
        if count >= self.limit:
            self._windows[key] = (index, count)
            return False
        self._windows[key] = (index, count + 1)
        return True

    def reset(self, key: str) -> None:
        self._windows.pop(key, None)
