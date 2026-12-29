"""Orders for articles."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Order:
    article: str
    amount: int
    customer: str = ""
