import pytest

from limiter import FixedWindowLimiter, TokenBucket


class Clock:
    def __init__(self, now=0.0):
        self.now = now

    def __call__(self):
        return self.now


def test_starts_full_and_refills():
    clock = Clock(100.0)
    bucket = TokenBucket(rate=2, size=3, clock=clock)
    assert bucket.allow("a", 3) is True
    assert bucket.allow("a") is False
    assert bucket.wait_time("a") == pytest.approx(0.5)
    clock.now += 0.5
    assert bucket.allow("a") is True


def test_does_not_fill_above_size():
    clock = Clock()
    bucket = TokenBucket(rate=10, size=5, clock=clock)
    assert bucket.allow("a", 5) is True
    clock.now = 1000.0
    assert bucket.allow("a", 5) is True
    assert bucket.allow("a", 1) is False
    assert bucket.wait_time("a", 1) == pytest.approx(0.1)


def test_keys_are_independent():
    clock = Clock()
    bucket = TokenBucket(1, 2, clock)
    assert bucket.allow("a", 2) is True
    assert bucket.allow("a", 1) is False
    assert bucket.allow("b", 2) is True
    assert bucket.allow("b", 1) is False


def test_cost_above_size_is_error():
    bucket = TokenBucket(1, 2, lambda: 0.0)
    for cost in (2.01, 3):
        with pytest.raises(ValueError):
            bucket.allow("a", cost)
        with pytest.raises(ValueError):
            bucket.wait_time("a", cost)


@pytest.mark.parametrize("cost", [0, -1, -0.5])
def test_cost_must_be_positive(cost):
    bucket = TokenBucket(1, 2, lambda: 0.0)
    with pytest.raises(ValueError):
        bucket.allow("a", cost)
    with pytest.raises(ValueError):
        bucket.wait_time("a", cost)


@pytest.mark.parametrize(("rate", "size"), [(0, 1), (-1, 1), (1, 0), (1, -2)])
def test_invalid_settings(rate, size):
    with pytest.raises(ValueError):
        TokenBucket(rate, size, lambda: 0.0)


def test_wait_time_does_not_use_tokens():
    clock = Clock()
    bucket = TokenBucket(rate=2, size=4, clock=clock)
    assert bucket.allow("a", 3) is True
    assert bucket.wait_time("a", 2) == pytest.approx(0.5)
    assert bucket.wait_time("a", 2) == pytest.approx(0.5)
    assert bucket.allow("a", 1) is True
    assert bucket.allow("a", 1) is False


def test_wait_time_for_new_key():
    bucket = TokenBucket(1, 2, lambda: 50.0)
    assert bucket.wait_time("new", 2) == 0.0
    assert bucket.allow("new", 2) is True


def test_still_clock():
    clock = Clock(42.0)
    bucket = TokenBucket(rate=2, size=3, clock=clock)
    assert bucket.allow("a", 3) is True
    for _ in range(3):
        assert bucket.allow("a") is False
        assert bucket.wait_time("a") == pytest.approx(0.5)
    assert bucket.allow("a") is False
    clock.now += 0.5
    assert bucket.allow("a") is True


def test_many_small_steps():
    clock = Clock()
    bucket = TokenBucket(rate=10, size=1, clock=clock)
    for _ in range(2000):
        clock.now += 0.1
        assert bucket.allow("a") is True


def test_wait_time_after_float_wait():
    clock = Clock()
    bucket = TokenBucket(rate=3, size=1, clock=clock)
    assert bucket.allow("a", 1) is True
    wait = bucket.wait_time("a", 1)
    assert wait == pytest.approx(1 / 3)
    clock.now += wait
    assert bucket.allow("a", 1) is True


def test_failed_allow_keeps_tokens():
    clock = Clock()
    bucket = TokenBucket(rate=1, size=2, clock=clock)
    assert bucket.allow("a", 2) is True
    clock.now = 0.5
    assert bucket.allow("a", 1) is False
    assert bucket.wait_time("a", 1) == pytest.approx(0.5)


def test_clock_going_backwards():
    clock = Clock(10.0)
    bucket = TokenBucket(1, 2, clock)
    assert bucket.allow("a", 2) is True
    clock.now = 5.0
    assert bucket.wait_time("a", 1) == pytest.approx(1.0)
    clock.now = 10.5
    assert bucket.allow("a", 1) is False
    clock.now = 11.0
    assert bucket.allow("a", 1) is True


def test_fixed_window_still_works():
    limiter = FixedWindowLimiter(1, 5, lambda: 0.0)
    assert limiter.allow("a") is True
    assert limiter.allow("a") is False
