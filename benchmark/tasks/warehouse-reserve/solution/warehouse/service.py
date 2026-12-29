"""The warehouse service that combines stock and prices."""

from collections.abc import Sequence

from .orders import Order, Reservation
from .prices import PriceList
from .stock import Stock


def _needed(orders: Sequence[Order]) -> dict[str, int]:
    needed: dict[str, int] = {}
    for order in orders:
        if order.amount <= 0:
            raise ValueError(f"amount must be positive: {order.amount}")
        needed[order.article] = needed.get(order.article, 0) + order.amount
    return needed


class WarehouseService:
    def __init__(self, stock: Stock, prices: PriceList) -> None:
        self.stock = stock
        self.prices = prices
        self._reservations: dict[int, Reservation] = {}
        self._next_id = 1

    def add_stock(self, article: str, amount: int) -> None:
        self.stock.add(article, amount)

    def available(self, article: str) -> int:
        return self.stock.available(article)

    def buy(self, order: Order) -> int:
        cost = self.prices.cost(order)
        self.stock.take(order.article, order.amount)
        return cost

    def reserve(self, orders: Sequence[Order], now: int, ttl: int) -> Reservation:
        if ttl <= 0:
            raise ValueError(f"ttl must be positive: {ttl}")
        if not orders:
            raise ValueError("no orders to reserve")
        needed = _needed(orders)
        self.stock.reserve(needed)
        reservation = Reservation(id=self._next_id, orders=tuple(orders), expires_at=now + ttl)
        self._next_id += 1
        self._reservations[reservation.id] = reservation
        return reservation

    def release(self, reservation_id: int) -> None:
        if reservation_id not in self._reservations:
            raise KeyError(reservation_id)
        reservation = self._reservations.pop(reservation_id)
        self.stock.release(_needed(reservation.orders))

    def expire(self, now: int) -> list[int]:
        expired = sorted(
            reservation_id
            for reservation_id, reservation in self._reservations.items()
            if reservation.expires_at <= now
        )
        for reservation_id in expired:
            reservation = self._reservations.pop(reservation_id)
            self.stock.release(_needed(reservation.orders))
        return expired
