import pytest

from ttlcache import TTLCache


class FakeClock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now


def make_cache(max_size=2, ttl=10, start=0.0):
    clock = FakeClock()
    clock.now = start
    return TTLCache(max_size, ttl, clock), clock


def test_set_get_and_none_is_a_value():
    cache, _ = make_cache()
    cache.set("a", None)
    assert cache.get("a", "missing") is None
    assert cache.get("a") is None
    cache.set("b", 5)
    assert cache.get("b") == 5
    assert cache.get("missing", 42) == 42


def test_entry_expires_at_the_boundary():
    cache, clock = make_cache(ttl=10)
    cache.set("a", 1)
    clock.now = 9.999
    assert cache.get("a") == 1
    clock.now = 10
    assert cache.get("a", "gone") == "gone"
    assert len(cache) == 0


def test_reading_does_not_extend_lifetime():
    cache, clock = make_cache(ttl=10)
    cache.set("a", 1)
    clock.now = 5
    assert cache.get("a") == 1
    clock.now = 10
    assert cache.get("a", "gone") == "gone"


def test_reading_counts_as_recent_use():
    cache, _ = make_cache(max_size=2)
    cache.set("a", 1)
    cache.set("b", 2)
    assert cache.get("a") == 1
    cache.set("c", 3)
    assert cache.get("b", "gone") == "gone"
    assert cache.get("a") == 1
    assert cache.get("c") == 3


def test_updating_refreshes_value_time_and_use():
    cache, clock = make_cache(max_size=2, ttl=10)
    cache.set("a", 1)
    cache.set("b", 2)
    clock.now = 5
    cache.set("a", 10)
    clock.now = 10
    assert cache.get("a") == 10
    assert cache.get("b", "gone") == "gone"
    cache.set("c", 3)
    assert cache.get("a") == 10
    assert cache.get("c") == 3


def test_expired_entries_do_not_push_out_living_ones():
    cache, clock = make_cache(max_size=2, ttl=10)
    cache.set("a", 1)
    clock.now = 1
    cache.set("b", 2)
    clock.now = 5
    assert cache.get("a") == 1
    clock.now = 10
    cache.set("c", 3)
    assert cache.get("b") == 2
    assert cache.get("c") == 3
    assert cache.get("a", "gone") == "gone"
    assert len(cache) == 2


def test_get_on_expired_entry_removes_it():
    cache, clock = make_cache(ttl=5)
    cache.set("a", 1)
    clock.now = 5
    assert cache.get("a", "gone") == "gone"
    assert "a" not in cache
    assert len(cache) == 0


def test_keys_order_and_delete_clear():
    cache, clock = make_cache(max_size=3, ttl=10)
    cache.set("a", 1)
    clock.now = 1
    cache.set("b", 2)
    clock.now = 2
    cache.set("c", 3)
    assert cache.get("a") == 1
    assert cache.keys() == ["b", "c", "a"]
    cache.delete("b")
    cache.delete("missing")
    assert cache.keys() == ["c", "a"]
    cache.clear()
    assert cache.keys() == []
    assert len(cache) == 0


def test_contains_does_not_count_as_use():
    cache, _ = make_cache(max_size=2)
    cache.set("a", 1)
    cache.set("b", 2)
    assert "a" in cache
    cache.set("c", 3)
    assert cache.get("a", "gone") == "gone"
    assert cache.get("b") == 2


def test_invalid_arguments():
    clock = FakeClock()
    with pytest.raises(ValueError):
        TTLCache(0, 10, clock)
    with pytest.raises(ValueError):
        TTLCache(2, 0, clock)
    with pytest.raises(ValueError):
        TTLCache(2, -1, clock)
