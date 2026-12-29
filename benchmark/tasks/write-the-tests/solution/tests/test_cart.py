from decimal import Decimal

import pytest

from cart import Cart, Item, round_money


def test_round_money_rounds_halves_away_from_zero():
    assert round_money(Decimal("0.005")) == Decimal("0.01")
    assert round_money(Decimal("0.015")) == Decimal("0.02")
    assert round_money(Decimal("1.234")) == Decimal("1.23")


def test_subtotal_uses_quantity():
    cart = Cart()
    cart.add(Item("apple", Decimal("1.25"), 3))
    cart.add(Item("bread", Decimal("2.10")))
    assert cart.subtotal() == Decimal("5.85")


def test_adding_same_name_merges_quantities_and_updates_price():
    cart = Cart()
    cart.add(Item("apple", Decimal("1.00"), 2))
    cart.add(Item("apple", Decimal("1.50"), 3))
    assert cart.subtotal() == Decimal("7.50")


def test_discount_bulk_threshold():
    under = Cart()
    under.add(Item("book", Decimal("99.99")))
    assert under.discount() == Decimal("0.00")
    at = Cart()
    at.add(Item("book", Decimal("100.00")))
    assert at.discount() == Decimal("5.00")


def test_discount_is_capped_at_fifty_percent():
    cart = Cart()
    cart.add(Item("bike", Decimal("100.00")))
    cart.apply_discount(Decimal("48"))
    assert cart.discount() == Decimal("50.00")


def test_discount_rounds_halves_away_from_zero():
    cart = Cart()
    cart.add(Item("candy", Decimal("0.05")))
    cart.apply_discount(Decimal("10"))
    assert cart.discount() == Decimal("0.01")


def test_tax_uses_amount_after_discount():
    cart = Cart()
    cart.add(Item("book", Decimal("100.00")))
    assert cart.discount() == Decimal("5.00")
    assert cart.tax() == Decimal("9.50")


def test_total_subtracts_discount_and_adds_tax():
    cart = Cart()
    cart.add(Item("book", Decimal("100.00")))
    assert cart.total() == Decimal("104.50")


def test_custom_tax_rate_and_discount():
    cart = Cart(Decimal("0.20"))
    cart.add(Item("book", Decimal("40.00")))
    cart.apply_discount(Decimal("10"))
    assert cart.discount() == Decimal("4.00")
    assert cart.tax() == Decimal("7.20")
    assert cart.total() == Decimal("43.20")


def test_remove_and_validation():
    with pytest.raises(ValueError):
        Cart(Decimal("-0.01"))
    with pytest.raises(ValueError):
        Cart().add(Item("x", Decimal("-1")))
    with pytest.raises(ValueError):
        Cart().add(Item("x", Decimal("1"), 0))
    cart = Cart()
    with pytest.raises(ValueError):
        cart.apply_discount(Decimal("-1"))
    with pytest.raises(ValueError):
        cart.apply_discount(Decimal("50.01"))
    cart.add(Item("x", Decimal("1")))
    cart.remove("x")
    assert cart.subtotal() == Decimal("0.00")
    with pytest.raises(KeyError):
        cart.remove("x")
