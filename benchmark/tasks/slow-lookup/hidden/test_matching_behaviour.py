import time

from matching import find_pairs, unmatched_orders


def test_basic_order_and_values():
    orders = [
        {"id": 1, "amount": 50},
        {"id": 2, "amount": 50},
        {"id": 3, "amount": 80},
    ]
    payments = [
        {"order_id": 2, "amount": 50},
        {"order_id": 1, "amount": 40},
        {"order_id": 1, "amount": 50},
        {"order_id": 3, "amount": 80},
    ]
    assert find_pairs(orders, payments) == [
        (orders[0], payments[2]),
        (orders[1], payments[0]),
        (orders[2], payments[3]),
    ]


def test_duplicates_on_both_sides():
    orders = [{"id": 7, "amount": 3}, {"id": 7, "amount": 3}]
    payments = [
        {"order_id": 7, "amount": 3},
        {"order_id": 7, "amount": 3},
        {"order_id": 7, "amount": 3},
    ]
    pairs = find_pairs(orders, payments)
    assert pairs == [
        (orders[0], payments[0]),
        (orders[0], payments[1]),
        (orders[0], payments[2]),
        (orders[1], payments[0]),
        (orders[1], payments[1]),
        (orders[1], payments[2]),
    ]


def test_duplicate_payments_keep_input_order():
    orders = [{"id": 1, "amount": 9}]
    payments = [
        {"order_id": 1, "amount": 9, "tag": "first"},
        {"order_id": 1, "amount": 9, "tag": "second"},
    ]
    assert find_pairs(orders, payments) == [(orders[0], payments[0]), (orders[0], payments[1])]


def test_entries_without_partner():
    orders = [
        {"id": 1, "amount": 10},
        {"id": 2, "amount": 20},
        {"id": 3, "amount": 30},
    ]
    payments = [
        {"order_id": 2, "amount": 99},
        {"order_id": 4, "amount": 30},
        {"order_id": 3, "amount": 30},
    ]
    assert find_pairs(orders, payments) == [(orders[2], payments[2])]
    assert unmatched_orders(orders, payments) == [orders[0], orders[1]]


def test_empty_inputs():
    assert find_pairs([], []) == []
    assert find_pairs([{"id": 1, "amount": 1}], []) == []
    assert find_pairs([], [{"order_id": 1, "amount": 1}]) == []
    assert unmatched_orders([], []) == []


def test_same_id_with_different_amount():
    orders = [{"id": 1, "amount": 10}, {"id": 1, "amount": 20}]
    payments = [{"order_id": 1, "amount": 20}, {"order_id": 1, "amount": 20}]
    assert find_pairs(orders, payments) == [
        (orders[1], payments[0]),
        (orders[1], payments[1]),
    ]


def test_result_uses_original_dicts_and_does_not_change_inputs():
    order = {"id": 1, "amount": 10}
    payment = {"order_id": 1, "amount": 10}
    orders = [order]
    payments = [payment]
    pairs = find_pairs(orders, payments)
    assert pairs[0][0] is order
    assert pairs[0][1] is payment
    assert orders == [{"id": 1, "amount": 10}]
    assert payments == [{"order_id": 1, "amount": 10}]


def test_large_input_is_fast():
    orders = [{"id": i, "amount": i % 1000} for i in range(20_000)]
    payments = [{"order_id": i, "amount": i % 1000} for i in range(20_000)]
    started = time.perf_counter()
    pairs = find_pairs(orders, payments)
    elapsed = time.perf_counter() - started
    assert elapsed < 5
    assert len(pairs) == 20_000
    assert pairs[0] == (orders[0], payments[0])
    assert pairs[-1] == (orders[-1], payments[-1])
