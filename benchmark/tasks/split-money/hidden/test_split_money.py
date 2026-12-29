import pytest

from money import format_amount, parse_amount, split


def test_split_exact():
    assert split(1000, [1, 1, 1, 1]) == [250, 250, 250, 250]


def test_split_remainders():
    assert split(100, [1, 1, 1]) == [34, 33, 33]
    assert split(5, [1, 1, 1]) == [2, 2, 1]
    assert split(10, [1, 2, 3]) == [2, 3, 5]


def test_split_zero_weight():
    assert split(100, [1, 0, 1, 1]) == [34, 0, 33, 33]
    assert split(100, [0, 1]) == [0, 100]


def test_split_negative_refund():
    assert split(-100, [1, 1, 1]) == [-34, -33, -33]
    assert split(-5, [1, 2, 3]) == [-1, -2, -2]


@pytest.mark.parametrize(
    ("cents", "weights"),
    [
        (1, [1, 1, 1]),
        (7, [2, 3, 5]),
        (-999, [1, 0, 4, 4]),
        (10**18 + 1, [1, 1]),
        (123456789012345678901, [7, 11, 13, 17]),
    ],
)
def test_split_keeps_total(cents, weights):
    shares = split(cents, weights)
    assert len(shares) == len(weights)
    assert sum(shares) == cents
    assert all(isinstance(share, int) for share in shares)


def test_split_large_amount():
    assert split(10**18 + 1, [1, 1]) == [500000000000000001, 500000000000000000]


def test_split_does_not_change_weights():
    weights = [1, 2, 3]
    split(101, weights)
    assert weights == [1, 2, 3]


@pytest.mark.parametrize("weights", [[], [0], [0, 0], [-1], [1, -2], [1.5], [1, "2"], [True]])
def test_split_rejects_weights(weights):
    with pytest.raises(ValueError):
        split(100, weights)


def test_split_rejects_non_integer_cents():
    with pytest.raises(ValueError):
        split(10.0, [1, 1])
    with pytest.raises(ValueError):
        split(True, [1, 1])


def test_amount_helpers_still_work():
    assert parse_amount("-12.50") == -1250
    assert format_amount(-1250) == "-12.50"
