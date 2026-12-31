"""Orders and reservations for articles."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Order:
    article: str
    amount: int
    customer: str = ""


@dataclass(frozen=True)
class Reservation:
    id: int
    orders: tuple[Order, ...]
    expires_at: int
