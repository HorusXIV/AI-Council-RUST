from datetime import date

from workdays import add_working_days, count_working_days, is_working_day


def test_is_working_day():
    assert is_working_day(date(2024, 1, 8))
    assert not is_working_day(date(2024, 1, 6))
    assert not is_working_day(date(2024, 1, 8), {date(2024, 1, 8)})


def test_add_positive_working_days():
    assert add_working_days(date(2024, 1, 8), 5) == date(2024, 1, 15)
    assert add_working_days(date(2024, 1, 8), 1, {date(2024, 1, 9)}) == date(2024, 1, 10)
    assert add_working_days(date(2024, 1, 8), 0) == date(2024, 1, 8)


def test_count_positive_working_days():
    assert count_working_days(date(2024, 1, 8), date(2024, 1, 15)) == 5
    assert count_working_days(date(2024, 1, 8), date(2024, 1, 15), {date(2024, 1, 10)}) == 4
    assert count_working_days(date(2024, 1, 8), date(2024, 1, 8)) == 0
