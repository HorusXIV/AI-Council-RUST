"""The warehouse service that combines stock and prices."""

from .orders import Order
from .prices import PriceList
from .stock import Stock


class WarehouseService:
    def __init__(self, stock: Stock, prices: PriceList) -> None:
        self.stock = stock
        self.prices = prices

    def add_stock(self, article: str, amount: int) -> None:
        self.stock.add(article, amount)

    def available(self, article: str) -> int:
        return self.stock.amount(article)

    def buy(self, order: Order) -> int:
        cost = self.prices.cost(order)
        self.stock.take(order.article, order.amount)
        return cost
