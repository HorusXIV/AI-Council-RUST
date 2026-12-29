"""Stable ordering of tasks by their dependencies."""

import heapq
from collections.abc import Iterable

from .tasks import Task


def order(tasks: Iterable[Task]) -> list[str]:
    """Return task names so that every dependency comes first."""
    items = list(tasks)
    position = {task.name: index for index, task in enumerate(items)}
    dependencies = {task.name: task.depends_on for task in items}
    for task in items:
        for dependency in task.depends_on:
            if dependency not in position:
                raise ValueError(f"task {task.name!r} has unknown dependency {dependency!r}")
    waiting = {name: 0 for name in position}
    users = {name: [] for name in position}
    for task in items:
        for dependency in dict.fromkeys(task.depends_on):
            waiting[task.name] += 1
            users[dependency].append(task.name)
    ready = [position[name] for name in position if waiting[name] == 0]
    heapq.heapify(ready)
    result = []
    while ready:
        name = items[heapq.heappop(ready)].name
        result.append(name)
        for user in users[name]:
            waiting[user] -= 1
            if waiting[user] == 0:
                heapq.heappush(ready, position[user])
    if len(result) != len(items):
        raise ValueError(f"cycle: {_cycle(items, waiting, position)}")
    return result


def _cycle(items: list[Task], waiting: dict[str, int], position: dict[str, int]) -> str:
    remaining = {task.name for task in items if waiting[task.name] > 0}
    dependencies = {task.name: task.depends_on for task in items}
    current = min(remaining, key=position.__getitem__)
    path = []
    seen = {}
    while current not in seen:
        seen[current] = len(path)
        path.append(current)
        current = next(dependency for dependency in dependencies[current] if dependency in remaining)
    return " -> ".join(path[seen[current] :])
