from datetime import date

import pytest

from workdays import add_working_days, count_working_days, is_working_day


def test_is_working_day():
    assert is_working_day(date(2024, 1, 8))
    assert not is_working_day(date(2024, 1, 6))
    assert not is_working_day(date(2024, 1, 8), {date(2024, 1, 8)})


@pytest.mark.parametrize(
    ("start", "days", "holidays", "expected"),
    [
        (date(2024, 1, 8), 5, None, date(2024, 1, 15)),
        (date(2024, 1, 8), 1, {date(2024, 1, 9)}, date(2024, 1, 10)),
        (date(2024, 1, 6), 1, None, date(2024, 1, 8)),
        (date(2024, 1, 6), 2, None, date(2024, 1, 9)),
        (date(2024, 1, 7), 1, None, date(2024, 1, 8)),
        (date(2024, 1, 6), 1, {date(2024, 1, 8)}, date(2024, 1, 9)),
        (date(2024, 1, 6), 0, None, date(2024, 1, 6)),
        (date(2024, 1, 8), 0, {date(2024, 1, 8)}, date(2024, 1, 8)),
        (date(2024, 1, 8), -1, None, date(2024, 1, 5)),
        (date(2024, 1, 8), -5, None, date(2024, 1, 1)),
        (date(2024, 1, 7), -1, None, date(2024, 1, 5)),
        (date(2024, 1, 8), -1, {date(2024, 1, 5)}, date(2024, 1, 4)),
        (date(2024, 1, 5), 1, {date(2024, 1, 6)}, date(2024, 1, 8)),
        (date(2024, 1, 5), 2, {date(2024, 1, 6)}, date(2024, 1, 9)),
    ],
)
def test_add_working_days(start, days, holidays, expected):
    assert add_working_days(start, days, holidays) == expected


@pytest.mark.parametrize(
    ("start", "end", "holidays", "expected"),
    [
        (date(2024, 1, 8), date(2024, 1, 15), None, 5),
        (date(2024, 1, 8), date(2024, 1, 12), None, 4),
        (date(2024, 1, 8), date(2024, 1, 8), None, 0),
        (date(2024, 1, 8), date(2024, 1, 8), {date(2024, 1, 8)}, 0),
        (date(2024, 1, 6), date(2024, 1, 8), None, 0),
        (date(2024, 1, 6), date(2024, 1, 9), None, 1),
        (date(2024, 1, 7), date(2024, 1, 8), None, 0),
        (date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 10)}, 4),
        (date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 8)}, 4),
        (date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 15)}, 5),
        (date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 13)}, 5),
        (date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 14)}, 5),
        (date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 20)}, 5),
        (date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 10), date(2024, 1, 13)}, 4),
        (date(2024, 1, 15), date(2024, 1, 8), None, -5),
        (date(2024, 1, 15), date(2024, 1, 8), {date(2024, 1, 10)}, -4),
        (date(2024, 1, 9), date(2024, 1, 6), None, -1),
    ],
)
def test_count_working_days(start, end, holidays, expected):
    assert count_working_days(start, end, holidays) == expected
