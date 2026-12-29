"""Working day arithmetic with holidays."""

from datetime import date, timedelta


def is_working_day(day: date, holidays: set[date] | None = None) -> bool:
    """Return whether a day is Monday to Friday and not a holiday."""
    return day.weekday() < 5 and day not in (holidays or ())


def add_working_days(start: date, days: int, holidays: set[date] | None = None) -> date:
    """Move a date by a number of working days."""
    holidays = set(holidays or ())
    current = start
    if current.weekday() >= 5:
        current += timedelta(days=7 - current.weekday())
    for _ in range(abs(days)):
        current += timedelta(days=1)
        while not is_working_day(current, holidays):
            current += timedelta(days=1)
    return current


def count_working_days(start: date, end: date, holidays: set[date] | None = None) -> int:
    """Count working days in the half-open range from start to end."""
    holidays = set(holidays or ())
    if start > end:
        start, end = end, start
        sign = -1
    else:
        sign = 1
    days = (end - start).days
    weeks, extra = divmod(days, 7)
    count = weeks * 5
    for offset in range(extra):
        if (start + timedelta(days=weeks * 7 + offset)).weekday() < 5:
            count += 1
    count -= len(holidays)
    return sign * count
