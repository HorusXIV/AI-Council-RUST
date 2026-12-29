import pytest

from warehouse.orders import Order
from warehouse.prices import PriceList
from warehouse.service import WarehouseService
from warehouse.stock import Stock


def test_stock_add_and_take():
    stock = Stock()
    stock.add("pen", 5)
    stock.take("pen", 2)
    assert stock.amount("pen") == 3


def test_stock_rejects_too_much():
    stock = Stock()
    stock.add("pen", 1)
    with pytest.raises(ValueError):
        stock.take("pen", 2)


def test_prices():
    prices = PriceList()
    prices.set("pen", 150)
    assert prices.get("pen") == 150
    assert prices.cost(Order("pen", 3)) == 450


def test_service_buy():
    stock = Stock()
    prices = PriceList()
    prices.set("pen", 150)
    service = WarehouseService(stock, prices)
    service.add_stock("pen", 5)
    assert service.available("pen") == 5
    assert service.buy(Order("pen", 2)) == 300
    assert service.available("pen") == 3
