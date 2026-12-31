"""Tasks with dependencies in a simple text format."""

from collections.abc import Iterable
from dataclasses import dataclass


@dataclass(frozen=True)
class Task:
    """One task and the names of the tasks that must come before it."""

    name: str
    depends_on: tuple[str, ...] = ()


def parse_tasks(text: str) -> list[Task]:
    """Read tasks from lines such as 'build: fetch, compile'.

    Empty lines and text after '#' are ignored.
    """
    tasks = []
    for number, raw in enumerate(text.splitlines(), start=1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        name, separator, rest = line.partition(":")
        name = name.strip()
        if not separator or not name:
            raise ValueError(f"line {number}: expected 'name: dependencies'")
        depends_on = tuple(part.strip() for part in rest.split(",") if part.strip())
        tasks.append(Task(name=name, depends_on=depends_on))
    return tasks


def format_tasks(tasks: Iterable[Task]) -> str:
    """Write tasks as text that `parse_tasks` can read again."""
    lines = []
    for task in tasks:
        dependencies = ", ".join(task.depends_on)
        lines.append(f"{task.name}: {dependencies}" if dependencies else f"{task.name}:")
    return "".join(f"{line}\n" for line in lines)
