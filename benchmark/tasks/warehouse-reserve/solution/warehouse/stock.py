"""Amounts of articles in stock."""


class Stock:
    def __init__(self) -> None:
        self._amounts: dict[str, int] = {}
        self._reserved: dict[str, int] = {}

    def add(self, article: str, amount: int) -> None:
        if amount <= 0:
            raise ValueError(f"amount must be positive: {amount}")
        self._amounts[article] = self._amounts.get(article, 0) + amount

    def amount(self, article: str) -> int:
        return self._amounts.get(article, 0)

    def available(self, article: str) -> int:
        return self.amount(article) - self._reserved.get(article, 0)

    def reserve(self, needed: dict[str, int]) -> None:
        for article, amount in needed.items():
            if amount <= 0:
                raise ValueError(f"amount must be positive: {amount}")
            if self.available(article) < amount:
                free = self.available(article)
                raise ValueError(f"not enough available stock for {article!r}: want {amount}, have {free}")
        for article, amount in needed.items():
            self._reserved[article] = self._reserved.get(article, 0) + amount

    def release(self, needed: dict[str, int]) -> None:
        for article, amount in needed.items():
            self._reserved[article] -= amount
            if self._reserved[article] == 0:
                del self._reserved[article]

    def take(self, article: str, amount: int) -> None:
        if amount <= 0:
            raise ValueError(f"amount must be positive: {amount}")
        if self.available(article) < amount:
            free = self.available(article)
            raise ValueError(f"not enough stock for {article!r}: want {amount}, have {free}")
        self._amounts[article] -= amount
