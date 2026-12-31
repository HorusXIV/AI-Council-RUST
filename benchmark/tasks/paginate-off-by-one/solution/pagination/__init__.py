"""Split lists into pages and build navigation links.

A page is a list of at most `per_page` items. Pages are numbered from 1,
and the last page may be shorter than the others.
"""

DEFAULT_PER_PAGE = 10


def page_count(item_count: int, per_page: int = DEFAULT_PER_PAGE) -> int:
    """Return the number of pages needed for `item_count` items.

    `per_page` must be at least 1.
    """
    if per_page < 1:
        raise ValueError("per_page must be at least 1")
    if item_count <= 0:
        return 0
    return (item_count + per_page - 1) // per_page


def paginate(items: list, page: int, per_page: int = DEFAULT_PER_PAGE) -> list:
    """Return the items on `page`, counting pages from 1.

    The returned list is independent of `items`.
    """
    if per_page < 1:
        raise ValueError("per_page must be at least 1")
    if page < 1 or page > page_count(len(items), per_page):
        raise ValueError(f"page must be between 1 and {page_count(len(items), per_page)}")
    start = (page - 1) * per_page
    return list(items[start : start + per_page])


def page_links(page: int, total_pages: int) -> dict[str, int | None]:
    """Return the previous and next page numbers for `page`.

    The result has the keys "previous" and "next".
    """
    if total_pages <= 0 or page < 1 or page > total_pages:
        return {"previous": None, "next": None}
    previous = page - 1 if page > 1 else None
    next_page = page + 1 if page < total_pages else None
    return {"previous": previous, "next": next_page}
