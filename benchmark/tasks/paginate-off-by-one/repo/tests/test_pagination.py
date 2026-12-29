import pytest

from pagination import page_links, paginate


def test_middle_page():
    assert paginate(list(range(25)), 2, 10) == list(range(10, 20))


def test_last_page():
    assert paginate(list(range(25)), 3, 10) == [20, 21, 22, 23, 24]


def test_links_inside():
    assert page_links(2, 3) == {"previous": 1, "next": 3}


def test_first_link():
    assert page_links(1, 2) == {"previous": None, "next": 2}


def test_bad_per_page():
    with pytest.raises(ValueError):
        paginate([1, 2, 3], 1, 0)
