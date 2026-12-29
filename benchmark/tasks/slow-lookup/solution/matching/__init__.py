"""Find orders and payments that belong together.

An order is a dictionary with the keys "id" and "amount". A payment is a
dictionary with the keys "order_id" and "amount". A payment belongs to an
order when both values are equal.
"""

from collections.abc import Iterable
from typing import Any


def matches(order: dict[str, Any], payment: dict[str, Any]) -> bool:
    """Return whether `payment` pays for `order`."""
    return order["id"] == payment["order_id"] and order["amount"] == payment["amount"]


def find_pairs(
    orders: Iterable[dict[str, Any]],
    payments: Iterable[dict[str, Any]],
) -> list[tuple[dict[str, Any], dict[str, Any]]]:
    """Return every matching (order, payment) pair.

    Orders keep their input order, and for each order its matching payments keep
    their input order. An order or payment without a partner appears in no pair.
    """
    by_key: dict[tuple[Any, Any], list[dict[str, Any]]] = {}
    for payment in payments:
        by_key.setdefault((payment["order_id"], payment["amount"]), []).append(payment)
    pairs = []
    for order in orders:
        for payment in by_key.get((order["id"], order["amount"]), ()):
            pairs.append((order, payment))
    return pairs


def unmatched_orders(
    orders: Iterable[dict[str, Any]],
    payments: Iterable[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Return the orders that have no matching payment, in input order."""
    paid = {(payment["order_id"], payment["amount"]) for payment in payments}
    return [order for order in orders if (order["id"], order["amount"]) not in paid]
