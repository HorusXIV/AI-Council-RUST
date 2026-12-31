import pytest

from limiter import FixedWindowLimiter


def test_window_limits_per_key():
    now = [0.0]
    limiter = FixedWindowLimiter(2, 10, lambda: now[0])
    assert limiter.allow("a") is True
    assert limiter.allow("a") is True
    assert limiter.allow("a") is False
    assert limiter.allow("b") is True
    now[0] = 10.0
    assert limiter.allow("a") is True


def test_reset():
    limiter = FixedWindowLimiter(1, 5, lambda: 3.0)
    assert limiter.allow("a") is True
    assert limiter.allow("a") is False
    limiter.reset("a")
    assert limiter.allow("a") is True


@pytest.mark.parametrize(("limit", "seconds"), [(0, 1), (1, 0), (-1, 1), (1, -1)])
def test_invalid_settings(limit, seconds):
    with pytest.raises(ValueError):
        FixedWindowLimiter(limit, seconds, lambda: 0.0)
