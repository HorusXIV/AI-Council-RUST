import pytest

from durations import format_seconds, parse


@pytest.mark.parametrize(
    ("text", "seconds"),
    [("90", 90), ("1h30m", 5400), ("1h 30m", 5400), (" 2D 1S ", 172801), ("0s", 0), ("1d1h1m1", 90061), ("10m", 600)],
)
def test_valid(text, seconds):
    assert parse(text) == seconds


@pytest.mark.parametrize("text", ["", "  ", "5x", "-5m", "1.5h", "30m 1h", "1h 1h", "h", "1h, 2m", "5 5"])
def test_invalid(text):
    with pytest.raises(ValueError) as error:
        parse(text)
    assert text in str(error.value)


def test_both_ways():
    assert all(parse(format_seconds(n)) == n for n in range(0, 200_000, 997))
