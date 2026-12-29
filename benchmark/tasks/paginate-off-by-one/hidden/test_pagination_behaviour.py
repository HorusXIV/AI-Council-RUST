import pytest

from pagination import page_count, page_links, paginate


def test_page_count_exact_multiple():
    assert [page_count(n, 10) for n in (10, 20, 30)] == [1, 2, 3]


def test_page_count_other_values():
    assert [page_count(n, 10) for n in (0, 1, 9, 11, 21, 25)] == [0, 1, 1, 2, 3, 3]


def test_page_count_custom_page_size():
    assert page_count(12, 4) == 3
    assert page_count(13, 4) == 4


def test_page_count_negative_and_bad_size():
    assert page_count(-5, 3) == 0
    with pytest.raises(ValueError):
        page_count(5, 0)


def test_paginate_exact_multiple_last_page():
    assert paginate(list(range(20)), 2, 10) == list(range(10, 20))


def test_paginate_returns_new_list_without_changing_input():
    items = [1, 2, 3, 4, 5]
    page = paginate(items, 1, 3)
    assert page == [1, 2, 3]
    assert items == [1, 2, 3, 4, 5]
    page.append(99)
    assert items == [1, 2, 3, 4, 5]


@pytest.mark.parametrize("page", [0, -1, 3, 4])
def test_paginate_page_out_of_range(page):
    with pytest.raises(ValueError):
        paginate(list(range(20)), page, 10)


def test_paginate_empty_and_bad_page_size():
    with pytest.raises(ValueError):
        paginate([], 1, 10)
    with pytest.raises(ValueError):
        paginate([1, 2, 3], 1, 0)


def test_page_links_edges():
    assert page_links(1, 1) == {"previous": None, "next": None}
    assert page_links(1, 3) == {"previous": None, "next": 2}
    assert page_links(3, 3) == {"previous": 2, "next": None}


def test_page_links_outside_range():
    for page in (0, -1, 4, 10):
        assert page_links(page, 3) == {"previous": None, "next": None}
    assert page_links(1, 0) == {"previous": None, "next": None}
    assert page_links(0, 0) == {"previous": None, "next": None}
