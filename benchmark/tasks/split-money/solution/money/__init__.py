"""Money in integer cents."""

import re

_AMOUNT = re.compile(r"([+-])?(\d+)(?:\.(\d{1,2}))?")


def _check_cents(value: int) -> None:
    if not isinstance(value, int) or isinstance(value, bool):
        raise ValueError(f"not an integer amount: {value!r}")


def parse_amount(text: str) -> int:
    """Turn "-12.50" into -1250 cents."""
    match = _AMOUNT.fullmatch(text.strip())
    if match is None:
        raise ValueError(f"not an amount: {text!r}")
    sign, whole, fraction = match.groups()
    cents = int(whole) * 100 + int((fraction or "").ljust(2, "0"))
    if sign == "-":
        return -cents
    return cents


def format_amount(cents: int) -> str:
    """Turn -1250 cents into "-12.50"."""
    _check_cents(cents)
    sign = "-" if cents < 0 else ""
    whole, fraction = divmod(abs(cents), 100)
    return f"{sign}{whole}.{fraction:02d}"


def sum_amounts(amounts: list[int]) -> int:
    """Add amounts given in cents."""
    for amount in amounts:
        _check_cents(amount)
    return sum(amounts)


def split(cents: int, weights: list[int]) -> list[int]:
    """Divide cents by weights and return one share in cents per weight."""
    _check_cents(cents)
    if not weights:
        raise ValueError("weights must not be empty")
    for weight in weights:
        if not isinstance(weight, int) or isinstance(weight, bool) or weight < 0:
            raise ValueError(f"not a non-negative integer weight: {weight!r}")
    total = sum(weights)
    if total == 0:
        raise ValueError("at least one weight must be positive")
    sign = -1 if cents < 0 else 1
    amount = abs(cents)
    shares = []
    remainders = []
    for weight in weights:
        share, remainder = divmod(amount * weight, total)
        shares.append(share)
        remainders.append(remainder)
    leftover = amount - sum(shares)
    order = sorted(range(len(weights)), key=lambda index: (-remainders[index], index))
    for index in order[:leftover]:
        shares[index] += 1
    return [sign * share for share in shares]
