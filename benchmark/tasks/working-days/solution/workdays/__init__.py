"""Working day arithmetic with holidays."""

from datetime import date, timedelta


def is_working_day(day: date, holidays: set[date] | None = None) -> bool:
    """Return whether a day is Monday to Friday and not a holiday."""
    return day.weekday() < 5 and day not in (holidays or ())


def add_working_days(start: date, days: int, holidays: set[date] | None = None) -> date:
    """Move a date by a number of working days."""
    holidays = set(holidays or ())
    current = start
    step = 1 if days >= 0 else -1
    remaining = abs(days)
    while remaining:
        current += timedelta(days=step)
        if is_working_day(current, holidays):
            remaining -= 1
    return current


def count_working_days(start: date, end: date, holidays: set[date] | None = None) -> int:
    """Count working days in the half-open range from start to end."""
    holidays = set(holidays or ())
    if start <= end:
        first, last, sign = start, end, 1
    else:
        first, last, sign = end, start, -1
    count = 0
    current = first
    while current < last:
        if is_working_day(current, holidays):
            count += 1
        current += timedelta(days=1)
    return sign * count
