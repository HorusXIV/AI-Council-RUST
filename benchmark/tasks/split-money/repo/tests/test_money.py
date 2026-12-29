import pytest

from money import format_amount, parse_amount, sum_amounts


@pytest.mark.parametrize(("text", "cents"), [("12.50", 1250), ("-3", -300), ("0.5", 50), ("+1.25", 125)])
def test_parse_amount(text, cents):
    assert parse_amount(text) == cents


def test_parse_amount_rejects():
    with pytest.raises(ValueError):
        parse_amount("1.234")


def test_format_amount():
    assert [format_amount(c) for c in (0, 1250, -300, 5)] == ["0.00", "12.50", "-3.00", "0.05"]


def test_sum_amounts():
    assert sum_amounts([1250, -300, 5]) == 955
