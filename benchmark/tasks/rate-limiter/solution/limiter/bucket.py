"""A token bucket limiter."""

from collections.abc import Callable

TOLERANCE = 1e-9


class TokenBucket:
    """Token bucket limiter with one bucket per key."""

    def __init__(self, rate: float, size: float, clock: Callable[[], float]) -> None:
        if rate <= 0 or size <= 0:
            raise ValueError("rate and size must be greater than 0")
        self.rate = rate
        self.size = size
        self.clock = clock
        self._buckets: dict[str, tuple[float, float]] = {}

    def _check_cost(self, cost: float) -> None:
        if cost <= 0:
            raise ValueError("cost must be greater than 0")
        if cost > self.size:
            raise ValueError("cost must not be larger than size")

    def _update(self, key: str) -> tuple[float, float]:
        now = self.clock()
        if key not in self._buckets:
            return self.size, now
        tokens, last = self._buckets[key]
        if now > last:
            tokens = min(self.size, tokens + (now - last) * self.rate)
            last = now
        return tokens, last

    def allow(self, key: str, cost: float = 1) -> bool:
        self._check_cost(cost)
        tokens, last = self._update(key)
        if tokens + TOLERANCE >= cost:
            self._buckets[key] = (max(0.0, tokens - cost), last)
            return True
        self._buckets[key] = (tokens, last)
        return False

    def wait_time(self, key: str, cost: float = 1) -> float:
        self._check_cost(cost)
        if key not in self._buckets:
            return 0.0
        tokens, last = self._update(key)
        self._buckets[key] = (tokens, last)
        if tokens + TOLERANCE >= cost:
            return 0.0
        return (cost - tokens) / self.rate
