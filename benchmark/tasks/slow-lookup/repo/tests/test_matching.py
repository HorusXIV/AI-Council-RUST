from matching import find_pairs, matches, unmatched_orders


def test_matches():
    order = {"id": 1, "amount": 50}
    assert matches(order, {"order_id": 1, "amount": 50})
    assert not matches(order, {"order_id": 1, "amount": 51})
    assert not matches(order, {"order_id": 2, "amount": 50})


def test_find_pairs_basic():
    orders = [{"id": 1, "amount": 50}, {"id": 2, "amount": 70}]
    payments = [{"order_id": 2, "amount": 50}, {"order_id": 2, "amount": 70}, {"order_id": 1, "amount": 50}]
    assert find_pairs(orders, payments) == [
        (orders[0], payments[2]),
        (orders[1], payments[1]),
    ]


def test_find_pairs_duplicates():
    orders = [{"id": 1, "amount": 10}, {"id": 1, "amount": 10}]
    payments = [{"order_id": 1, "amount": 10}, {"order_id": 1, "amount": 10}]
    assert len(find_pairs(orders, payments)) == 4


def test_unmatched_orders():
    orders = [{"id": 1, "amount": 10}, {"id": 2, "amount": 20}]
    payments = [{"order_id": 2, "amount": 20}]
    assert unmatched_orders(orders, payments) == [orders[0]]
