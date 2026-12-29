from decimal import Decimal

from cart import Cart


def test_empty_cart_is_free():
    assert Cart().total() == Decimal("0.00")
