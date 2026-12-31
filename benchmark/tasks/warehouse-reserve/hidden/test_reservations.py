import pytest

from warehouse.orders import Order, Reservation
from warehouse.prices import PriceList
from warehouse.service import WarehouseService
from warehouse.stock import Stock


def make_service():
    stock = Stock()
    prices = PriceList()
    for article, cents in (("pen", 150), ("book", 900), ("mug", 500)):
        prices.set(article, cents)
    service = WarehouseService(stock, prices)
    service.add_stock("pen", 10)
    service.add_stock("book", 5)
    service.add_stock("mug", 4)
    return service


def test_reserve_returns_reservation():
    service = make_service()
    pen = Order("pen", 3, "ada")
    book = Order("book", 2)
    reservation = service.reserve([pen, book], now=100, ttl=30)
    assert isinstance(reservation, Reservation)
    assert reservation.id == 1
    assert reservation.orders == (pen, book)
    assert reservation.expires_at == 130


def test_reserve_keeps_amount_out_of_available():
    service = make_service()
    service.reserve([Order("pen", 4), Order("book", 1)], now=100, ttl=30)
    assert service.available("pen") == 6
    assert service.available("book") == 4
    assert service.available("mug") == 4


def test_reserve_all_or_nothing_on_shortage():
    service = make_service()
    with pytest.raises(ValueError):
        service.reserve([Order("pen", 3), Order("mug", 5)], now=100, ttl=30)
    assert service.available("pen") == 10
    assert service.available("mug") == 4
    reservation = service.reserve([Order("pen", 1)], now=100, ttl=30)
    assert reservation.id == 1


def test_reserve_adds_up_duplicate_articles():
    service = make_service()
    service.reserve([Order("pen", 4), Order("pen", 3)], now=100, ttl=30)
    assert service.available("pen") == 3
    with pytest.raises(ValueError):
        service.reserve([Order("pen", 4)], now=100, ttl=30)
    assert service.available("pen") == 3


def test_reserve_validates_ttl_and_amounts():
    service = make_service()
    with pytest.raises(ValueError):
        service.reserve([Order("pen", 1)], now=100, ttl=0)
    with pytest.raises(ValueError):
        service.reserve([Order("pen", 0)], now=100, ttl=30)
    assert service.available("pen") == 10


def test_reserve_rejects_empty_orders():
    service = make_service()
    with pytest.raises(ValueError):
        service.reserve([], now=100, ttl=30)
    assert service.available("pen") == 10


def test_release_frees_amount():
    service = make_service()
    reservation = service.reserve([Order("pen", 6), Order("book", 2)], now=100, ttl=30)
    assert service.available("pen") == 4
    service.release(reservation.id)
    assert service.available("pen") == 10
    assert service.available("book") == 5
    with pytest.raises(KeyError):
        service.release(reservation.id)


def test_release_unknown_id():
    service = make_service()
    with pytest.raises(KeyError):
        service.release(42)


def test_expire_waits_until_expiry_time():
    service = make_service()
    reservation = service.reserve([Order("pen", 2)], now=100, ttl=30)
    assert service.expire(129) == []
    assert service.available("pen") == 8
    assert service.expire(130) == [reservation.id]
    assert service.available("pen") == 10


def test_expire_returns_ids_once_in_order():
    service = make_service()
    first = service.reserve([Order("pen", 1)], now=100, ttl=10)
    second = service.reserve([Order("book", 1)], now=100, ttl=20)
    third = service.reserve([Order("mug", 1)], now=100, ttl=30)
    assert service.expire(120) == [first.id, second.id]
    assert service.expire(120) == []
    assert service.expire(130) == [third.id]
    assert service.available("pen") == 10
    assert service.available("book") == 5
    assert service.available("mug") == 4


def test_buy_cannot_use_reserved_stock():
    service = make_service()
    service.reserve([Order("book", 4)], now=100, ttl=30)
    with pytest.raises(ValueError):
        service.buy(Order("book", 2))
    assert service.available("book") == 1
    assert service.buy(Order("book", 1)) == 900
    assert service.available("book") == 0


def test_ids_are_not_reused_after_release_or_expire():
    service = make_service()
    first = service.reserve([Order("pen", 1)], now=100, ttl=10)
    service.release(first.id)
    second = service.reserve([Order("pen", 1)], now=100, ttl=10)
    service.expire(110)
    third = service.reserve([Order("pen", 1)], now=200, ttl=10)
    assert (first.id, second.id, third.id) == (1, 2, 3)


def test_existing_behavior_stays():
    service = make_service()
    reservation = service.reserve([Order("book", 2)], now=50, ttl=5)
    assert service.buy(Order("pen", 3)) == 450
    assert service.available("pen") == 7
    service.release(reservation.id)
    assert service.available("book") == 5
