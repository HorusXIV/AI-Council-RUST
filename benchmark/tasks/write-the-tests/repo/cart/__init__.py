"""A small shopping cart with discounts and rounding."""

from dataclasses import dataclass
from decimal import ROUND_HALF_UP, Decimal

CENT = Decimal("0.01")


def round_money(amount: Decimal) -> Decimal:
    """Round an amount to cents, with halves away from zero."""
    return amount.quantize(CENT, rounding=ROUND_HALF_UP)


@dataclass
class Item:
    name: str
    price: Decimal
    quantity: int = 1


class Cart:
    def __init__(self, tax_rate: Decimal = Decimal("0.10")):
        if tax_rate < 0:
            raise ValueError("tax rate cannot be negative")
        self.tax_rate = tax_rate
        self.items: list[Item] = []
        self.discount_percent = Decimal("0")

    def add(self, item: Item) -> None:
        if item.quantity <= 0:
            raise ValueError("quantity must be positive")
        if item.price < 0:
            raise ValueError("price cannot be negative")
        for existing in self.items:
            if existing.name == item.name:
                existing.quantity += item.quantity
                existing.price = item.price
                return
        self.items.append(item)

    def remove(self, name: str) -> None:
        for index, existing in enumerate(self.items):
            if existing.name == name:
                del self.items[index]
                return
        raise KeyError(name)

    def apply_discount(self, percent: Decimal) -> None:
        if percent < 0 or percent > 50:
            raise ValueError("discount must be between 0 and 50")
        self.discount_percent = Decimal(percent)

    def subtotal(self) -> Decimal:
        return round_money(sum((item.price * item.quantity for item in self.items), Decimal("0")))

    def discount(self) -> Decimal:
        percent = self.discount_percent
        if self.subtotal() >= 100:
            percent += 5
        percent = min(percent, Decimal("50"))
        return round_money(self.subtotal() * percent / 100)

    def tax(self) -> Decimal:
        taxable = self.subtotal() - self.discount()
        return round_money(taxable * self.tax_rate)

    def total(self) -> Decimal:
        return self.subtotal() - self.discount() + self.tax()
