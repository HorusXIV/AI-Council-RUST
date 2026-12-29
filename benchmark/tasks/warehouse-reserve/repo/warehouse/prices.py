"""Prices in cents for articles."""

from .orders import Order


class PriceList:
    def __init__(self) -> None:
        self._prices: dict[str, int] = {}

    def set(self, article: str, cents: int) -> None:
        if cents < 0:
            raise ValueError(f"price must not be negative: {cents}")
        self._prices[article] = cents

    def get(self, article: str) -> int:
        if article not in self._prices:
            raise KeyError(article)
        return self._prices[article]

    def cost(self, order: Order) -> int:
        return self.get(order.article) * order.amount
