"""Import people from CSV text."""

import csv
import io
from dataclasses import dataclass


@dataclass(frozen=True)
class Person:
    name: str
    email: str
    age: int


@dataclass(frozen=True)
class RowError:
    line: int
    reason: str


@dataclass(frozen=True)
class ImportResult:
    people: list[Person]
    errors: list[RowError]


def _check(name: str, email: str, age_text: str) -> tuple[str | None, int | None]:
    if not name:
        return "name: empty", None
    if email.count("@") != 1 or " " in email:
        return "email: invalid", None
    first, last = email.split("@")
    if not first or not last:
        return "email: invalid", None
    try:
        age = int(age_text)
    except ValueError:
        return "age: not a number", None
    if not 0 <= age <= 150:
        return "age: out of range", None
    return None, age


def import_people(text: str) -> ImportResult:
    """Read people from CSV text."""
    people: list[Person] = []
    errors: list[RowError] = []
    reader = csv.DictReader(io.StringIO(text))
    for row in reader:
        name = (row.get("name") or "").strip()
        email = (row.get("email") or "").strip()
        age_text = (row.get("age") or "").strip()
        if not (name or email or age_text):
            continue
        reason, age = _check(name, email, age_text)
        if reason is not None:
            errors.append(RowError(reader.line_num, reason))
            break
        people.append(Person(name, email, age))
    return ImportResult(people, errors)
