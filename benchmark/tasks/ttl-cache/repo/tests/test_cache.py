import pytest

from ttlcache import Cache


def test_get_and_set():
    cache = Cache(3)
    assert cache.get("a") is None
    cache.set("a", 1)
    assert cache.get("a") == 1
    assert len(cache) == 1
    assert "a" in cache


def test_evicts_oldest_insertion():
    cache = Cache(2)
    cache.set("a", 1)
    cache.set("b", 2)
    assert cache.get("a") == 1
    cache.set("c", 3)
    assert cache.keys() == ["b", "c"]
    assert cache.get("a", "missing") == "missing"


def test_update_and_delete():
    cache = Cache(2)
    cache.set("a", 1)
    cache.set("b", 2)
    cache.set("a", 10)
    assert cache.items() == [("a", 10), ("b", 2)]
    cache.delete("a")
    cache.delete("missing")
    assert cache.keys() == ["b"]
    cache.clear()
    assert len(cache) == 0


def test_max_size_must_be_positive():
    with pytest.raises(ValueError, match="max_size"):
        Cache(0)
