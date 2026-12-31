"""Amounts of articles in stock."""


class Stock:
    def __init__(self) -> None:
        self._amounts: dict[str, int] = {}

    def add(self, article: str, amount: int) -> None:
        if amount <= 0:
            raise ValueError(f"amount must be positive: {amount}")
        self._amounts[article] = self._amounts.get(article, 0) + amount

    def amount(self, article: str) -> int:
        return self._amounts.get(article, 0)

    def take(self, article: str, amount: int) -> None:
        if amount <= 0:
            raise ValueError(f"amount must be positive: {amount}")
        if self.amount(article) < amount:
            raise ValueError(f"not enough stock for {article!r}: want {amount}, have {self.amount(article)}")
        self._amounts[article] -= amount
