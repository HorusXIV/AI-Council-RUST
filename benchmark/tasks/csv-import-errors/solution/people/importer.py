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
    if text.startswith("\ufeff"):
        text = text[1:]
    people: list[Person] = []
    errors: list[RowError] = []
    reader = csv.reader(io.StringIO(text))
    try:
        next(reader)
    except StopIteration:
        return ImportResult(people, errors)
    while True:
        start_line = reader.line_num + 1
        try:
            row = next(reader)
        except StopIteration:
            break
        except csv.Error as error:
            errors.append(RowError(start_line, f"columns: {error}"))
            continue
        if not row or all(not cell.strip() for cell in row):
            continue
        if len(row) != 3:
            errors.append(RowError(start_line, "columns: expected name, email, age"))
            continue
        name, email, age_text = (cell.strip() for cell in row)
        reason, age = _check(name, email, age_text)
        if reason is not None:
            errors.append(RowError(start_line, reason))
            continue
        people.append(Person(name, email, age))
    return ImportResult(people, errors)
